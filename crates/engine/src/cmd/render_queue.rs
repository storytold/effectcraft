//! Render Queue: Composition ▸ Add to Render Queue, the queue's Render Settings / Output Module /
//! Output To / Log, Render and Stop, Notify, storage overflow folders, and the Render Settings /
//! Output Module templates (Edit ▸ Templates).
//!
//! Items are addressed by `item` (the stable id from `renderQueue.add` / `renderQueue.list`) or
//! `index` (1-based, the # column). Remove, Render checkbox, Render Settings, Output Module, Output
//! To, Move, Apply Template and Log also take `items` (ids): one change to all of them, one undo
//! step.

use std::collections::HashMap;

use effectcraft_project::output_version::{MAX_TYPED, NO_SEQUENCES, VERSION_TOKEN, Version, set_version, split, version_of_template};
use effectcraft_project::render_queue::{
    AAC_KBPS_PER_CHANNEL, AlphaMode, AudioFormat, AudioOutput, Channels, ColorDepth, CurrentOrOff, DEFAULT_SEQUENCE_TEMPLATE, DEFAULT_TEMPLATE, EffectsMode,
    ExrBitDepth, ExrCompression, FieldRender, OPUS_RATE, OutputFormat, OutputModule, PostRenderAction, ProResProfile, Pulldown, RESIZE_PRESETS, RenderLog,
    RenderQuality, RenderQueueItem, RenderSettings, RenderStatus, ResizeQuality, SwitchOverride, TimeSpan, post_render_parse, without_project_extension,
};
use effectcraft_project::render_templates::{RenderTemplates, TemplateKind, TemplateSlot};
use effectcraft_time::Tick;
use serde_json::{Value, json};

use super::{CommandSpec, always, b_p, bad, comp_id, f_p, fit, has_comp, int_p, str_p, uint_fit, uint_of, uint_p};
use crate::{EngineError, Result, Session, cmd, query};

fn can_add(s: &Session) -> std::result::Result<(), String> {
    not_rendering(s)?;
    if s.comp_for_queue(&Value::Null).is_ok() { Ok(()) } else { Err("select or open a composition".into()) }
}
fn not_rendering(s: &Session) -> std::result::Result<(), String> {
    if s.is_rendering() { Err("the render queue is rendering".into()) } else { Ok(()) }
}
fn has_items(s: &Session) -> std::result::Result<(), String> {
    not_rendering(s)?;
    if s.project.render_queue.is_empty() { Err("the render queue is empty".into()) } else { Ok(()) }
}
fn has_queued(s: &Session) -> std::result::Result<(), String> {
    not_rendering(s)?;
    if s.exporter.is_none() {
        return Err("export is not available in this build".into());
    }
    if s.project.render_queue.iter().any(RenderQueueItem::is_queued) { Ok(()) } else { Err("nothing is queued".into()) }
}
fn rendering(s: &Session) -> std::result::Result<(), String> {
    if s.is_rendering() { Ok(()) } else { Err("not rendering".into()) }
}

/// Index of the item named by `item` (id) or `index` (1-based).
fn item_index(s: &Session, p: &Value, cmd: &str) -> Result<usize> {
    let q = &s.project.render_queue;
    if let Some(id) = uint_p(p, "item")? {
        return q.iter().position(|i| i.id == id).ok_or_else(|| bad(cmd, format!("no render queue item {id}")));
    }
    if let Some(n) = uint_p(p, "index")? {
        return n.checked_sub(1).and_then(|i| usize::try_from(i).ok()).filter(|i| *i < q.len()).ok_or_else(|| bad(cmd, format!("no render queue item #{n}")));
    }
    if q.len() == 1 {
        return Ok(0);
    }
    Err(bad(cmd, "pass `item` (id) or `index` (1-based)"))
}

/// Indices of the items named by `items` (ids; queue order, each once), else the one item of
/// [`item_index`].
fn item_indices(s: &Session, p: &Value, cmd: &str) -> Result<Vec<usize>> {
    let Some(v) = p.get("items") else { return Ok(vec![item_index(s, p, cmd)?]) };
    let ids = v.as_array().ok_or_else(|| bad(cmd, "items: [id, …]"))?;
    if ids.is_empty() {
        return Err(bad(cmd, "items: name at least one item"));
    }
    let q = &s.project.render_queue;
    let mut out = Vec::with_capacity(ids.len().min(q.len()));
    let parse = |id| uint_of(Some(id), "items")?.ok_or_else(|| bad(cmd, "items: [id, …]"));
    let missing = |id| bad(cmd, format!("no render queue item {id}"));
    if ids.len() <= 32 || q.len() <= 16 {
        for id in ids {
            let id = parse(id)?;
            let i = q.iter().position(|it| it.id == id).ok_or_else(|| missing(id))?;
            if !out.contains(&i) {
                out.push(i);
            }
        }
        out.sort_unstable();
    } else {
        // Match position() even for duplicate stored IDs. Validate in request order,
        // then emit each selected position once in queue order.
        let mut first = HashMap::with_capacity(q.len());
        for (i, item) in q.iter().enumerate() {
            first.entry(item.id).or_insert(i);
        }
        let mut selected = vec![false; q.len()];
        for id in ids {
            let id = parse(id)?;
            let &i = first.get(&id).ok_or_else(|| missing(id))?;
            selected[i] = true;
        }
        out.extend(selected.into_iter().enumerate().filter_map(|(i, picked)| picked.then_some(i)));
    }
    Ok(out)
}

/// The answer of a command that changed the items at `ix`: the item's listing, or with `items`
/// the listing of each.
fn items_json(s: &Session, p: &Value, ix: &[usize]) -> Value {
    let q = &s.project.render_queue;
    let one = |i: usize| q.get(i).map(|it| item_json(s, it, i)).unwrap_or(Value::Null);
    if p.get("items").is_some() { json!({"items": ix.iter().map(|i| one(*i)).collect::<Vec<_>>()}) } else { ix.first().map(|i| one(*i)).unwrap_or(Value::Null) }
}

/// `output` moved into `folder`, keeping its file name (or name template).
fn in_folder(output: &str, folder: &str) -> String {
    let name = output.rsplit(['/', '\\']).next().unwrap_or(output);
    let sep = if folder.contains('\\') && !folder.contains('/') { '\\' } else { '/' };
    let base = folder.trim_end_matches(['/', '\\']);
    format!("{base}{sep}{name}")
}

fn time_p(p: &Value, k: &str) -> Option<Tick> {
    f_p(p, k).map(Tick::from_seconds_f64)
}

/// Parse an enum parameter.
fn enum_p<T>(p: &Value, k: &str, cmd: &str, parse: fn(&str) -> Option<T>, help: &str) -> Result<Option<T>> {
    match p.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(v)) => parse(v).map(Some).ok_or_else(|| bad(cmd, format!("{k}: {help}"))),
        Some(Value::Bool(b)) => parse(if *b { "on" } else { "off" }).map(Some).ok_or_else(|| bad(cmd, format!("{k}: {help}"))),
        Some(Value::Number(n)) => parse(&n.to_string()).map(Some).ok_or_else(|| bad(cmd, format!("{k}: {help}"))),
        Some(_) => Err(bad(cmd, format!("{k}: {help}"))),
    }
}

/// Apply Render Settings parameters (`template` first, then the individual settings). Any
/// individual change makes the settings "Custom".
fn apply_settings(rs: &mut RenderSettings, templates: &RenderTemplates, p: &Value, cmd: &str) -> Result<bool> {
    let mut any = false;
    if let Some(t) = str_p(p, "template") {
        *rs = templates.render_settings(t).ok_or_else(|| bad(cmd, format!("no Render Settings template “{t}”")))?;
        any = true;
    }
    let before = rs.clone();
    if let Some(q) = str_p(p, "quality") {
        rs.quality = match q.to_ascii_lowercase().as_str() {
            "best" => RenderQuality::Best,
            "draft" => RenderQuality::Draft,
            _ => return Err(bad(cmd, "quality: best|draft")),
        };
    }
    match p.get("resolution") {
        Some(Value::String(r)) => {
            rs.resolution = match r.to_ascii_lowercase().as_str() {
                "full" => 1.0,
                "half" => 0.5,
                "third" => 1.0 / 3.0,
                "quarter" => 0.25,
                _ => return Err(bad(cmd, "resolution: full|half|third|quarter|<scale>")),
            };
        }
        Some(Value::Number(n)) => {
            rs.resolution = n.as_f64().unwrap_or(1.0).clamp(0.01, 4.0);
        }
        _ => {}
    }
    let (start, mut end) = (time_p(p, "start"), time_p(p, "end"));
    if let Some(d) = time_p(p, "duration") {
        // Time Span ▸ Custom ▸ Duration: from the given (or current custom) start.
        let a = start.unwrap_or(match rs.time_span {
            TimeSpan::Custom { start, .. } => start,
            _ => Tick::ZERO,
        });
        end = Some(a + d);
    }
    if let Some(ts) = str_p(p, "timeSpan") {
        rs.time_span = match ts.to_ascii_lowercase().replace([' ', '_', '-'], "").as_str() {
            "workarea" | "workareaonly" => TimeSpan::WorkArea,
            "comp" | "lengthofcomp" | "full" => TimeSpan::LengthOfComp,
            "custom" => TimeSpan::Custom { start: start.unwrap_or(Tick::ZERO), end: end.unwrap_or(Tick::from_seconds_f64(1.0)) },
            _ => return Err(bad(cmd, "timeSpan: workArea|comp|custom")),
        };
    } else if start.is_some() || end.is_some() {
        let (a, b) = match rs.time_span {
            TimeSpan::Custom { start, end } => (start, end),
            _ => (Tick::ZERO, Tick(i64::MAX / 4)),
        };
        rs.time_span = TimeSpan::Custom { start: start.unwrap_or(a), end: end.unwrap_or(b) };
    }
    if let TimeSpan::Custom { start, end } = rs.time_span
        && end <= start
    {
        return Err(bad(cmd, "end must be after start"));
    }
    if let Some(u) = str_p(p, "proxyUse") {
        rs.proxy_use = effectcraft_project::render_queue::ProxyUse::parse(u).ok_or_else(|| bad(cmd, "proxyUse: current|all|comp|none"))?;
    }
    match p.get("frameRate") {
        Some(Value::Null) => {
            rs.frame_rate = None;
        }
        Some(v) => {
            let f = v.as_f64().filter(|f| *f > 0.0 && *f <= 1000.0).ok_or_else(|| bad(cmd, "frameRate: fps > 0 or null (comp rate)"))?;
            rs.frame_rate = Some(effectcraft_project::limits::decimal_rate(f));
        }
        None => {}
    }
    match p.get("motionBlur") {
        Some(Value::Bool(b)) => {
            rs.motion_blur = *b;
            if *b && rs.motion_blur_mode == SwitchOverride::OffForAll {
                rs.motion_blur_mode = SwitchOverride::Current;
            }
        }
        Some(_) => {
            let m = enum_p(p, "motionBlur", cmd, SwitchOverride::parse, "current|onForChecked|offForAll")?.unwrap_or_default();
            rs.motion_blur = m != SwitchOverride::OffForAll;
            rs.motion_blur_mode = m;
        }
        None => {}
    }
    if let Some(m) = enum_p(p, "frameBlending", cmd, SwitchOverride::parse, "current|onForChecked|offForAll")? {
        rs.frame_blending = m;
    }
    if let Some(f) = enum_p(p, "fieldRender", cmd, FieldRender::parse, "off|upper|lower")? {
        rs.field_render = f;
    }
    if let Some(f) = enum_p(p, "pulldown", cmd, Pulldown::parse, "off|WSSWW|SSWWW|SWWWS|WWWSS|WWSSW")? {
        rs.pulldown = f;
    }
    if let Some(e) = enum_p(p, "effects", cmd, EffectsMode::parse, "current|allOn|allOff")? {
        rs.effects = e;
    }
    if let Some(e) = enum_p(p, "solo", cmd, CurrentOrOff::parse, "current|allOff")? {
        rs.solo = e;
    }
    if let Some(e) = enum_p(p, "guideLayers", cmd, CurrentOrOff::parse, "current|allOff")? {
        rs.guide_layers = e;
    }
    if let Some(e) = enum_p(p, "colorDepth", cmd, ColorDepth::parse, "current|8|16|32")? {
        rs.color_depth = e;
    }
    if let Some(b) = b_p(p, "skipExisting") {
        rs.skip_existing = b;
    }
    if let Some(b) = b_p(p, "storageOverflow") {
        rs.storage_overflow = b;
    }
    if *rs != before {
        rs.name = "Custom".into();
        any = true;
    }
    Ok(any)
}

/// Apply a template to a module, keeping its output path (with the extension fixed).
fn apply_om_template(om: &mut OutputModule, t: &OutputModule) {
    let keep = om.output.clone();
    let old = om.format;
    *om = t.clone();
    om.output = keep;
    let f = om.format;
    om.format = old;
    om.set_format(f);
    om.channels = t.channels;
    om.name = t.name.clone();
}

/// The `exrCompression` parameter's values.
const EXR_COMPRESSIONS: &str = "none|rle|zips|zip|piz|pxr24|b44|b44a|dwaa|dwab";

/// The `format` parameter's values.
const FORMATS: &str = "format: h264|hevc|av1|prores|uncompressed|webm|png|jpeg|tiff|exr|tga|gif|wav|aiff";

/// `channels` (refusing RGBA where the format has no alpha) and `color`/`alphaMode`.
fn apply_channels_and_alpha(om: &mut OutputModule, p: &Value, cmd: &str) -> Result<()> {
    if let Some(c) = str_p(p, "channels") {
        om.channels = match c.to_ascii_lowercase().replace([' ', '+'], "").as_str() {
            "rgb" => Channels::Rgb,
            "rgba" | "rgbalpha" => Channels::Rgba,
            "alpha" | "alphaonly" => Channels::Alpha,
            _ => return Err(bad(cmd, "channels: rgb|rgba|alpha")),
        };
        if om.channels == Channels::Rgba && !om.supports_alpha() {
            let what = match om.format {
                OutputFormat::WebM => format!("{} WebM has no alpha channel (VP9 WebM has)", om.webm_codec.label()),
                f => format!("{} has no alpha channel", f.label()),
            };
            return Err(bad(cmd, what));
        }
    }
    if let Some(c) = str_p(p, "color").or(str_p(p, "alphaMode")) {
        om.alpha_mode = match c.to_ascii_lowercase().replace([' ', '(', ')'], "").as_str() {
            "straight" | "straightunmatted" => AlphaMode::Straight,
            "premultiplied" | "premultipliedmatted" | "premul" => AlphaMode::Premultiplied,
            _ => return Err(bad(cmd, "color: straight|premultiplied")),
        };
    }
    Ok(())
}

/// `crop` plus the flat dialog keys (`cropTop`… and `resizeWidth`/`resizeHeight`).
fn apply_crop(om: &mut OutputModule, roi: Option<[f64; 4]>, p: &Value, cmd: &str) -> Result<()> {
    match p.get("crop") {
        Some(Value::Bool(b)) => om.crop.enabled = *b,
        Some(c @ Value::Object(_)) => {
            om.crop.enabled = c.get("enabled").and_then(Value::as_bool).unwrap_or(true);
            for (k, v) in [("top", &mut om.crop.top), ("left", &mut om.crop.left), ("bottom", &mut om.crop.bottom), ("right", &mut om.crop.right)] {
                if let Some(n) = int_p(c, k)? {
                    *v = n.clamp(-20_000, 20_000) as i32;
                }
            }
            if let Some(u) = c.get("useRoi").and_then(Value::as_bool) {
                om.crop.use_roi = u;
                if u {
                    om.crop.roi = c.get("roi").and_then(|r| serde_json::from_value::<[f64; 4]>(r.clone()).ok()).or(roi);
                    if om.crop.roi.is_none() {
                        return Err(bad(
                            cmd,
                            "Use Region of Interest: the composition has no region of interest (View ▸ Region of Interest) — pass crop.roi [x, y, w, h]",
                        ));
                    }
                }
            }
        }
        Some(Value::Null) | None => {}
        Some(_) => return Err(bad(cmd, "crop: bool or {enabled?, useRoi?, roi?: [x,y,w,h], top?, left?, bottom?, right?}")),
    }
    // Flat keys (dialog forms): cropTop/cropLeft/cropBottom/cropRight, resizeWidth/resizeHeight.
    for (k, v) in [("cropTop", &mut om.crop.top), ("cropLeft", &mut om.crop.left), ("cropBottom", &mut om.crop.bottom), ("cropRight", &mut om.crop.right)] {
        if let Some(n) = p.get(k).and_then(Value::as_f64) {
            *v = (n.round() as i64).clamp(-20_000, 20_000) as i32;
            om.crop.enabled = true;
            om.crop.use_roi = false;
        }
    }
    for (k, v) in [("resizeWidth", &mut om.resize.width), ("resizeHeight", &mut om.resize.height)] {
        if let Some(n) = p.get(k).and_then(Value::as_f64) {
            *v = (n.round() as u32).clamp(1, 30_000);
            om.resize.enabled = true;
        }
    }
    Ok(())
}

/// `resize` (bool or object).
fn apply_resize(om: &mut OutputModule, p: &Value, cmd: &str) -> Result<()> {
    match p.get("resize") {
        Some(Value::Bool(b)) => om.resize.enabled = *b,
        Some(Value::Object(r)) => {
            om.resize.enabled = r.get("enabled").and_then(Value::as_bool).unwrap_or(true);
            if let Some(name) = r.get("preset").and_then(Value::as_str) {
                let (_, w, h) =
                    RESIZE_PRESETS.iter().find(|(n, _, _)| n.eq_ignore_ascii_case(name)).ok_or_else(|| bad(cmd, format!("no resize preset “{name}”")))?;
                (om.resize.width, om.resize.height) = (*w, *h);
                om.resize.lock_aspect = false;
            }
            if let Some(l) = r.get("lockAspect").and_then(Value::as_bool) {
                om.resize.lock_aspect = l;
            }
            if let Some(w) = uint_of(r.get("width"), "width")? {
                om.resize.width = fit::<u32>(w, "width")?.clamp(1, 30_000);
            }
            if let Some(h) = uint_of(r.get("height"), "height")? {
                om.resize.height = fit::<u32>(h, "height")?.clamp(1, 30_000);
            }
            if let Some(q) = r.get("quality").and_then(Value::as_str) {
                om.resize.quality = match q.to_ascii_lowercase().as_str() {
                    "low" | "bilinear" => ResizeQuality::Low,
                    "high" | "bicubic" => ResizeQuality::High,
                    _ => return Err(bad(cmd, "resize.quality: low|high")),
                };
            }
        }
        Some(Value::Null) | None => {}
        Some(_) => return Err(bad(cmd, "resize: bool or {enabled?, preset?, width?, height?, lockAspect?, quality?: low|high}")),
    }
    Ok(())
}

/// OpenEXR `exrCompression` and `exrBitDepth`.
fn apply_exr(om: &mut OutputModule, p: &Value, cmd: &str) -> Result<()> {
    if let Some(c) = enum_p(p, "exrCompression", cmd, ExrCompression::from_name, EXR_COMPRESSIONS)? {
        om.exr_compression = c;
    }
    if let Some(d) = enum_p(p, "exrBitDepth", cmd, ExrBitDepth::from_name, "half|float")? {
        om.exr_bit_depth = d;
    }
    Ok(())
}

/// Audio options skipped on an item whose format cannot use them, with the error a single item gets.
type AudioSkips = Vec<(&'static str, EngineError)>;

/// An audio option the format cannot use: the error, or a skip record when `skips` collects them.
fn refuse_audio(skips: &mut Option<&mut AudioSkips>, option: &'static str, e: EngineError) -> Result<()> {
    match skips {
        Some(list) => {
            list.push((option, e));
            Ok(())
        }
        None => Err(e),
    }
}

fn apply_still_depth(om: &mut OutputModule, p: &Value, cmd: &str) -> Result<()> {
    if let Some(bits) = uint_p(p, "stillBitDepth")? {
        use effectcraft_project::render_queue::StillBitDepth;
        if !matches!(om.format, OutputFormat::PngSequence | OutputFormat::TiffSequence) {
            return Err(bad(cmd, "stillBitDepth requires PNG or TIFF"));
        }
        om.still_bit_depth = match bits {
            8 => StillBitDepth::Bpc8,
            16 => StillBitDepth::Bpc16,
            _ => return Err(bad(cmd, "stillBitDepth: 8|16")),
        };
    }
    Ok(())
}

/// Apply Output Module parameters (`template` first). `roi`: the viewer's region of interest
/// (captured by `crop.useRoi`).
///
/// `skips` is `Some` when the same parameters go to several items: an audio option the resolved
/// format cannot use (`sampleRate` on WebM, `opusApplication` / `audioBitrate` off WebM) is then
/// left unapplied and recorded there instead of failing, and the caller decides.
fn apply_output(
    om: &mut OutputModule,
    templates: &RenderTemplates,
    roi: Option<[f64; 4]>,
    p: &Value,
    cmd: &str,
    mut skips: Option<&mut AudioSkips>,
) -> Result<bool> {
    let mut any = false;
    if let Some(t) = str_p(p, "template") {
        let t = templates.output_module(t).ok_or_else(|| bad(cmd, format!("no Output Module template “{t}”")))?;
        apply_om_template(om, &t);
        any = true;
    }
    let before = om.clone();
    if let Some(f) = str_p(p, "format") {
        let f = OutputFormat::from_name(f).ok_or_else(|| bad(cmd, FORMATS))?;
        om.set_format(f);
    }
    // Before Channels: the WebM codec decides whether alpha can be written, so an explicit
    // `channels: rgba` with `webmCodec: av1` is refused rather than dropped (#166).
    any |= apply_codec_options(om, p, cmd)?;
    apply_channels_and_alpha(om, p, cmd)?;
    if let Some(q) = f_p(p, "quality") {
        om.quality = q.clamp(1.0, 100.0) as u8;
    }
    if let Some(b) = f_p(p, "bitrate") {
        om.bitrate_kbps = b.clamp(50.0, 500_000.0) as u32;
    }
    if let Some(b) = b_p(p, "webmBitrate") {
        om.webm_bitrate = b;
    }
    if let Some(k) = uint_p(p, "keyframeInterval")? {
        om.keyframe_interval = k.min(100_000) as u32;
    }
    if let Some(pp) = str_p(p, "proresProfile") {
        om.prores_profile = ProResProfile::from_name(pp).ok_or_else(|| bad(cmd, "proresProfile: proxy|lt|standard|hq|4444|4444xq"))?;
    }
    apply_exr(om, p, cmd)?;
    apply_crop(om, roi, p, cmd)?;
    apply_resize(om, p, cmd)?;
    if let Some(a) = p.get("audio") {
        om.audio = match a {
            Value::Bool(true) => AudioOutput::On,
            Value::Bool(false) => AudioOutput::Off,
            Value::String(s) => match s.to_ascii_lowercase().as_str() {
                "auto" => AudioOutput::Auto,
                "on" => AudioOutput::On,
                "off" => AudioOutput::Off,
                _ => return Err(bad(cmd, "audio: auto|on|off")),
            },
            _ => return Err(bad(cmd, "audio: auto|on|off")),
        };
    }
    match p.get("audioChannels") {
        Some(v @ Value::Number(_)) => {
            om.audio_channels = match super::whole_u64(v) {
                Some(1) => 1,
                Some(2) => 2,
                _ => return Err(bad(cmd, "audioChannels: mono|stereo")),
            }
        }
        Some(Value::String(c)) => {
            om.audio_channels = match c.to_ascii_lowercase().as_str() {
                "mono" | "1" => 1,
                "stereo" | "2" => 2,
                _ => return Err(bad(cmd, "audioChannels: mono|stereo")),
            }
        }
        _ => {}
    }
    if let Some(f) = enum_p(p, "audioFormat", cmd, AudioFormat::parse, "16|24|32 (float)")? {
        om.audio_format = f;
    }
    if let Some(l) = b_p(p, "loop") {
        om.gif_loop = l;
    }
    if let Some(link) = p.get("includeProjectLink").filter(|v| !v.is_null()) {
        if link.as_bool() != Some(false) {
            return Err(bad(cmd, "includeProjectLink is unsupported. No output format embeds project links."));
        }
        om.include_project_link = false;
    }
    // (Without the `.ecproj` a save dialog filtered to projects appended, #293.)
    if let Some(o) = str_p(p, "output").or(str_p(p, "path")).map(without_project_extension) {
        om.output = o.to_string();
        // Only an extension the format doesn't write changes it: `.mp4` is H.264's, HEVC's and AV1's.
        if let Some(f) = OutputFormat::from_path(o).filter(|f| f.extension() != om.format.extension() && !o.contains("[fileExtension]")) {
            if p.get("format").is_some() {
                // An explicit format wins and the extension follows it, as choosing a format in
                // the Output Module renames Output To (#154: `--format hevc --out x.mp4`).
                om.set_format(om.format);
            } else {
                // `out.mov` with an H.264 module → ProRes, like picking a file type in Output To.
                let keep = om.output.clone();
                om.set_format(f);
                om.output = keep;
            }
        }
        // The format's extension exactly once (`Comp 2.mov.mov` → `Comp 2.mov`).
        om.output = om.format.with_extension(&om.output);
    }
    // Output To can select the codec by extension. Check audio options only once it is known.
    if let Some(r) = uint_fit::<u32>(p, "sampleRate")? {
        if om.format == OutputFormat::WebM && r != OPUS_RATE {
            refuse_audio(&mut skips, "sampleRate", bad(cmd, format!("WebM Opus requires sampleRate {OPUS_RATE} Hz")))?;
        }
        // WebM reports OPUS_RATE already; keep the saved PCM preference.
        if om.format != OutputFormat::WebM {
            om.audio_sample_rate = r.clamp(8_000, 192_000);
        }
    }
    if p.get("opusApplication").is_some_and(|v| !v.is_null()) {
        use effectcraft_project::render_queue::OpusApplication;
        let application = match str_p(p, "opusApplication") {
            Some(a) => Some(match a.to_ascii_lowercase().as_str() {
                "audio" | "music" => OpusApplication::Audio,
                "voip" | "voice" | "speech" => OpusApplication::Voip,
                _ => return Err(bad(cmd, "opusApplication: audio|voice")),
            }),
            None => None,
        };
        if om.format != OutputFormat::WebM {
            refuse_audio(&mut skips, "opusApplication", bad(cmd, "opusApplication is for WebM Opus only."))?;
        } else if let Some(a) = application {
            om.opus_application = a;
        }
    }
    if let Some(value) = p.get("audioBitrate").filter(|v| !v.is_null()) {
        if om.format != OutputFormat::WebM {
            let e = bad(cmd, format!("audioBitrate is for WebM Opus only. MP4 uses a fixed AAC target of {AAC_KBPS_PER_CHANNEL} kbps per channel."));
            refuse_audio(&mut skips, "audioBitrate", e)?;
        } else {
            let kbps = value.as_f64().ok_or_else(|| bad(cmd, "audioBitrate must be a number in kbps"))?;
            om.opus_bitrate_kbps = kbps.clamp(6.0, 510.0) as u32;
            any = true;
        }
    }
    // The output extension may have selected a different format above.
    apply_still_depth(om, p, cmd)?;
    // The output path can switch the module to or from H.264.
    use effectcraft_project::render_queue::H264Preset;
    let preset = |s: &str| match s.to_ascii_lowercase().as_str() {
        "speed" => Some(H264Preset::Speed),
        "balanced" => Some(H264Preset::Balanced),
        "quality" => Some(H264Preset::Quality),
        _ => None,
    };
    if let Some(value) = enum_p(p, "h264Preset", cmd, preset, "speed|balanced|quality")? {
        if om.format != OutputFormat::H264 {
            return Err(bad(cmd, "h264Preset requires H.264 output"));
        }
        om.h264_preset = value;
        any = true;
    }
    if *om != before {
        // Output To alone doesn't make the module custom.
        let mut o = om.clone();
        o.output = before.output.clone();
        if o != before {
            om.name = "Custom".into();
        }
        any = true;
    }
    Ok(any)
}

/// H.264 / HEVC / AV1 codec options and the WebM video codec.
fn apply_codec_options(om: &mut OutputModule, p: &Value, cmd: &str) -> Result<bool> {
    use effectcraft_project::render_queue::{CodecProfile, RateControlMode, VideoCodecOptions, WebmVideoCodec};
    let mut any = false;
    if let Some(c) = str_p(p, "webmCodec") {
        om.webm_codec = match c.to_ascii_lowercase().as_str() {
            "vp9" => WebmVideoCodec::Vp9,
            "av1" => WebmVideoCodec::Av1,
            _ => return Err(bad(cmd, "webmCodec: vp9|av1")),
        };
        if !om.supports_alpha() {
            om.channels = Channels::Rgb;
        }
        any = true;
    }
    if let Some(v) = str_p(p, "profile") {
        om.codec.profile = CodecProfile::from_name(v).ok_or_else(|| bad(cmd, "profile: main|main10"))?;
        any = true;
    }
    match p.get("level") {
        Some(Value::Null) => {
            om.codec.level = None;
            any = true;
        }
        Some(v) => {
            let s = match v {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            om.codec.level = VideoCodecOptions::parse_level(&s).ok_or_else(|| bad(cmd, "level: auto|null or a level like 4.1"))?;
            any = true;
        }
        None => {}
    }
    if let Some(v) = str_p(p, "rateControl") {
        om.codec.rate_control = RateControlMode::from_name(v).ok_or_else(|| bad(cmd, "rateControl: bitrate|quality"))?;
        any = true;
    }
    if let Some(q) = f_p(p, "quality") {
        om.codec.quality = q.clamp(1.0, 100.0) as u8;
    }
    Ok(any)
}

/// `versionNumber`: `true` (automatic: each render takes the next free number), `false` (no
/// version ending) or a number from 1 to 9999.
fn version_p(p: &Value, cmd: &str) -> Result<Option<Version>> {
    match p.get("versionNumber") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(true)) => Ok(Some(Version::Automatic)),
        Some(Value::Bool(false)) => Ok(Some(Version::Off)),
        Some(v) => match v.as_u64().filter(|n| (1..=u64::from(MAX_TYPED)).contains(n)) {
            Some(n) => Ok(Some(Version::Number(n as u32))),
            None => Err(bad(cmd, "versionNumber: true, false or a whole number from 1 to 9999")),
        },
    }
}

/// Version Number: set, replace or take out the version ending of a module's Output To.
fn apply_version(om: &mut OutputModule, version: Version, cmd: &str) -> Result<()> {
    if om.format.is_sequence() {
        if version != Version::Off {
            return Err(bad(cmd, NO_SEQUENCES));
        }
        // A token a sequence was given goes, as on a change to a sequence format.
        if om.output.contains(VERSION_TOKEN) {
            om.set_format(om.format);
        }
        return Ok(());
    }
    om.output = set_version(&om.output, version);
    Ok(())
}

/// `module` (1-based; 1 = the first output module).
fn module_p(s: &Session, i: usize, p: &Value, cmd: &str) -> Result<usize> {
    let n = uint_fit::<usize>(p, "module")?.unwrap_or(1);
    let have = s.project.render_queue[i].extra_outputs.len() + 1;
    if n == 0 || n > have {
        return Err(bad(cmd, format!("module must be 1..={have}")));
    }
    Ok(n - 1)
}

fn module_ref(it: &RenderQueueItem, m: usize) -> &OutputModule {
    if m == 0 { &it.output } else { &it.extra_outputs[m - 1] }
}

fn module_mut(it: &mut RenderQueueItem, m: usize) -> &mut OutputModule {
    if m == 0 { &mut it.output } else { &mut it.extra_outputs[m - 1] }
}

/// A finished item that is edited goes back to Queued (AE re-queues on change). A Done item has
/// its Render box unticked by the render, so editing it ticks the box again.
fn requeue(it: &mut RenderQueueItem) {
    if (it.render || matches!(it.status, RenderStatus::Done)) && !matches!(it.status, RenderStatus::Rendering) {
        it.render = true;
        it.status = RenderStatus::Queued;
    }
}

/// Report the effective track settings even for old templates and modules switched from PCM.
/// Keep the saved PCM preference for switching back.
fn report_audio(om: &OutputModule, module: &mut Value) {
    match om.format {
        OutputFormat::WebM => module["audio_sample_rate"] = json!(OPUS_RATE),
        OutputFormat::H264 | OutputFormat::Hevc | OutputFormat::Av1 => module["aac_target_kbps"] = json!(om.aac_target_kbps()),
        _ => {}
    }
}

fn item_json(s: &Session, it: &RenderQueueItem, index: usize) -> Value {
    let comp = s.project.comp(it.comp);
    let name = s.project.item(it.comp).map(|i| i.name.clone());
    let (w, h) = comp.map(|c| it.output.output_size(c, &it.settings)).unwrap_or((0, 0));
    let frames = comp.map(|c| it.settings.frame_count(c)).unwrap_or(0);
    let mut v = serde_json::to_value(it).unwrap_or(Value::Null);
    if let Some(o) = v.as_object_mut() {
        o.insert("index".into(), json!(index + 1));
        o.insert("compName".into(), json!(name));
        o.insert("statusLabel".into(), json!(it.status.label()));
        let output_path = s.listed_output(it, &it.output);
        // Version Number: the number the next render writes (for an item in the running render,
        // the one it writes), and whether it is the automatic one.
        let (number, automatic) = match version_of_template(&it.output.output) {
            Version::Automatic => {
                let stem = output_path.as_deref().and_then(|path| std::path::Path::new(path).file_stem()).and_then(|stem| stem.to_str());
                (stem.and_then(|stem| split(stem).1).map(|ending| ending.number), true)
            }
            Version::Number(number) => (Some(number), false),
            Version::Off => (None, false),
        };
        o.insert("versionNumber".into(), json!(number));
        o.insert("versionAutomatic".into(), json!(automatic));
        o.insert("outputPath".into(), json!(output_path));
        o.insert("renderBits".into(), json!(it.settings.color_depth.resolve(s.project.settings.bit_depth).bits()));
        o.insert("outputBits".into(), json!(it.output.output_bits()));
        o.insert("renderSettingsSummary".into(), json!(it.settings.summary()));
        o.insert("outputModuleSummary".into(), json!(it.output.summary()));
        if let Some(module) = o.get_mut("output") {
            report_audio(&it.output, module);
        }
        if let Some(modules) = o.get_mut("extra_outputs").and_then(Value::as_array_mut) {
            for (om, module) in it.extra_outputs.iter().zip(modules) {
                report_audio(om, module);
            }
        }
        let extra: Vec<Value> =
            it.extra_outputs.iter().map(|om| json!({"summary": om.summary(), "outputPath": s.listed_output(it, om), "outputBits": om.output_bits()})).collect();
        o.insert("outputModules".into(), json!(it.extra_outputs.len() + 1));
        o.insert("extraOutputs".into(), Value::Array(extra));
        o.insert("postRenderAction".into(), json!(it.post_render.label()));
        o.insert("logLabel".into(), json!(it.log.label()));
        // Errors Only writes its log only when the render fails, so it is shown once it exists.
        // With the automatic Version Number this is the log of the file shown, the next render's;
        // after a render has ended, that render's log is not named here.
        if let Some(p) = &output_path {
            let log = effectcraft_project::render_queue::log_path(p);
            if it.log != RenderLog::ErrorsOnly || s.services.exists(&log) {
                o.insert("logPath".into(), json!(log));
            }
        }
        o.insert("width".into(), json!(w));
        o.insert("height".into(), json!(h));
        o.insert("frames".into(), json!(frames));
    }
    v
}

/// `comps` (ids or names) each get an item, as one undo step; without it, the comp of
/// [`Session::comp_for_queue`].
fn add(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "renderQueue.add";
    let Some(list) = p.get("comps").filter(|v| !v.is_null()) else {
        let cid = s.comp_for_queue(p)?;
        return add_one(s, cid, p);
    };
    let list = list.as_array().ok_or_else(|| bad(C, "comps: [id|name, …]"))?;
    let mut cids = Vec::with_capacity(list.len().min(s.project.items.len()));
    for c in list {
        if !matches!(c, Value::Number(_) | Value::String(_)) {
            return Err(bad(C, "comps: [id|name, …]"));
        }
        let cid = comp_id(s, &json!({"comp": c}))?;
        if !cids.contains(&cid) {
            cids.push(cid);
        }
    }
    if cids.is_empty() {
        return Err(bad(C, "comps: name at least one composition"));
    }
    let mut one = p.clone();
    if let Some(o) = one.as_object_mut() {
        o.remove("comps");
    }
    let added = super::app_more::grouped(s, "Add to Render Queue", |s| cids.iter().map(|cid| add_one(s, *cid, &one)).collect::<Result<Vec<_>>>())?;
    let ids: Vec<Value> = added.iter().map(|v| v["item"].clone()).collect();
    Ok(json!({"items": added, "added": ids}))
}

fn add_one(s: &mut Session, cid: effectcraft_project::ItemId, p: &Value) -> Result<Value> {
    let mut it = RenderQueueItem::new(0, cid);
    // New items start from the Movie Default templates (Edit ▸ Templates).
    let templates = s.project.render_templates.clone();
    it.settings = templates.default_render_settings(TemplateSlot::Movie);
    it.output = templates.default_output_module(TemplateSlot::Movie);
    if let Some(f) = str_p(p, "format") {
        let f = OutputFormat::from_name(f).ok_or_else(|| bad("renderQueue.add", FORMATS))?;
        if f != it.output.format {
            it.output = OutputModule::for_format(f);
        }
    }
    apply_settings(&mut it.settings, &templates, p, "renderQueue.add")?;
    // "template" belongs to Render Settings on add, not Output Module.
    let mut output_params = p.clone();
    if let Some(object) = output_params.as_object_mut() {
        object.remove("template");
    }
    apply_output(&mut it.output, &templates, s.state.region_of_interest, &output_params, "renderQueue.add", None)?;
    let named = str_p(p, "output").or(str_p(p, "path")).is_some();
    let version = version_p(p, "renderQueue.add")?;
    match version {
        Some(version) => apply_version(&mut it.output, version, "renderQueue.add")?,
        // Settings ▸ Export ▸ Add Version Number to File Name: for a name the app picks. An
        // image sequence numbers its own files and is left as it is.
        None if s.prefs.export.version_number && !named && !it.output.format.is_sequence() => {
            it.output.output = set_version(&it.output.output, Version::Automatic);
        }
        None => {}
    }
    if !named {
        let chosen = it.output.output.clone();
        s.avoid_sources(&mut it);
        // A typed number names one file. Stepping aside with `_1` would put text after the
        // number (`Comp_r5_1` is no version), so it is refused.
        if matches!(version, Some(Version::Number(_))) && it.output.output != chosen {
            it.output.output = chosen;
            let name = s
                .resolve_output(&it)
                .and_then(|path| std::path::Path::new(&path).file_name().map(|name| name.to_string_lossy().into_owned()))
                .unwrap_or_default();
            return Err(bad("renderQueue.add", format!("another render queue item or a file the project uses has the name {name}; choose another number")));
        }
    }
    if let Some(l) = enum_p(p, "log", "renderQueue.add", RenderLog::parse, "errorsOnly|plusSettings|plusPerFrameInfo")? {
        it.log = l;
    }
    let id = s.edit("Add to Render Queue", None, |proj, _| {
        it.id = proj.render_queue.iter().map(|i| i.id).max().unwrap_or(0) + 1;
        let id = it.id;
        proj.render_queue.push(it);
        Ok(id)
    })?;
    let idx = s.project.render_queue.len() - 1;
    let mut v = item_json(s, &s.project.render_queue[idx], idx);
    v["item"] = json!(id);
    Ok(v)
}

fn remove(s: &mut Session, p: &Value) -> Result<Value> {
    let ix = item_indices(s, p, "renderQueue.remove")?;
    s.edit("Remove from Render Queue", None, |proj, _| {
        if let [i] = ix.as_slice() {
            proj.render_queue.remove(*i);
        } else {
            // item_indices returns sorted, unique positions. Compact the queue just once.
            let mut remove = ix.iter().copied().peekable();
            let mut index = 0;
            proj.render_queue.retain(|_| {
                let keep = remove.next_if_eq(&index).is_none();
                index += 1;
                keep
            });
        }
        Ok(())
    })?;
    Ok(json!({"remaining": s.project.render_queue.len(), "removed": ix.len()}))
}

/// `render` (default: the first item's opposite) for the item or every one of `items`.
fn set_render(s: &mut Session, p: &Value) -> Result<Value> {
    let ix = item_indices(s, p, "renderQueue.setRender")?;
    let on = b_p(p, "render").unwrap_or(!s.project.render_queue[ix[0]].render);
    s.edit("Render Queue: Render", None, |proj, _| {
        for i in &ix {
            let it = &mut proj.render_queue[*i];
            it.render = on;
            it.status = if on { RenderStatus::Queued } else { RenderStatus::Unqueued };
        }
        Ok(())
    })?;
    Ok(json!({"render": on}))
}

/// The same settings for the item or every one of `items`; each keeps what isn't given.
fn set_render_settings(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "renderQueue.setRenderSettings";
    let ix = item_indices(s, p, C)?;
    let mut changed = Vec::with_capacity(ix.len());
    let mut any = false;
    for i in &ix {
        let mut rs = s.project.render_queue[*i].settings.clone();
        any |= apply_settings(&mut rs, &s.project.render_templates, p, C)?;
        changed.push((*i, rs));
    }
    if !any {
        return Err(bad(C, "nothing to change"));
    }
    s.edit("Render Settings", None, |proj, _| {
        for (i, rs) in changed {
            let it = &mut proj.render_queue[i];
            it.settings = rs;
            requeue(it);
        }
        Ok(())
    })?;
    Ok(items_json(s, p, &ix))
}

/// The same Output Module changes for the item or every one of `items` (at `module`); each keeps
/// its own output name unless `output` is given. With several items, `sampleRate`, `opusApplication`
/// and `audioBitrate` apply only to the items whose format uses them; they fail only when no item does.
fn set_output_module(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "renderQueue.setOutputModule";
    let ix = item_indices(s, p, C)?;
    let post = match str_p(p, "postRenderAction") {
        Some(a) => Some(post_render_parse(a).ok_or_else(|| bad(C, "postRenderAction: none|import|importAndReplace|setProxy"))?),
        None => None,
    };
    let mut modules = Vec::with_capacity(ix.len());
    let mut any = false;
    // With several items an audio option goes to the items whose format can use it; the error a
    // single item gets is kept for an option no item can use.
    let mut skipped = AudioSkips::new();
    for i in &ix {
        let m = module_p(s, *i, p, C)?;
        let (om, changed) = output_module_change(s, *i, m, p, (ix.len() > 1).then_some(&mut skipped))?;
        any |= changed;
        modules.push((*i, m, om));
    }
    for n in 0..skipped.len() {
        let option = skipped[n].0;
        if skipped.iter().filter(|(o, _)| *o == option).count() == ix.len() {
            return Err(skipped.swap_remove(n).1);
        }
    }
    if !any && post.is_none() {
        return Err(bad(C, "nothing to change"));
    }
    s.edit("Output Module Settings", None, |proj, _| {
        for (i, m, om) in modules {
            let it = &mut proj.render_queue[i];
            *module_mut(it, m) = om;
            if let Some(a) = post {
                it.post_render = a;
            }
            requeue(it);
        }
        Ok(())
    })?;
    Ok(items_json(s, p, &ix))
}

/// Item `i`'s module `m` with the changes of `p`, and whether there were any. `skips`: see
/// [`apply_output`].
fn output_module_change(s: &Session, i: usize, m: usize, p: &Value, skips: Option<&mut AudioSkips>) -> Result<(OutputModule, bool)> {
    let mut om = module_ref(&s.project.render_queue[i], m).clone();
    let changed = apply_output(&mut om, &s.project.render_templates, s.state.region_of_interest, p, "renderQueue.setOutputModule", skips)?;

    // When aspect is locked, an explicit height-only edit must drive the size.
    // frame_size() derives height from width; calculate the matching width from the
    // cropped render bounds before storing the updated module.
    let width_given =
        p.get("resizeWidth").is_some() || p.get("resize").and_then(Value::as_object).is_some_and(|r| r.contains_key("width") || r.contains_key("preset"));
    let height_given = p.get("resizeHeight").is_some() || p.get("resize").and_then(Value::as_object).is_some_and(|r| r.contains_key("height"));
    if om.resize.enabled && om.resize.lock_aspect && height_given && !width_given {
        let item = &s.project.render_queue[i];
        let comp = s.project.comp(item.comp).ok_or(EngineError::NoComp)?;
        let (w, h) = item.settings.output_size(comp);
        let mut crop_only = om.clone();
        crop_only.resize.enabled = false;
        let (cw, ch) = crop_only.frame_size(w, h, item.settings.effective_scale(comp));
        om.resize.width = ((om.resize.height as f64 * cw as f64 / ch as f64).round() as u32).clamp(1, 30_000);
    }
    Ok((om, changed))
}

/// Output To for the item or every one of `items`: `path` (a file or name template), or `folder`,
/// which moves each output there and keeps its file name.
fn set_output(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "renderQueue.setOutput";
    let ix = item_indices(s, p, C)?;
    // `"keep"`: each item keeps the automatic number it has (the panel's choice for a selection).
    let keep = p.get("versionNumber").and_then(Value::as_str) == Some("keep");
    let version = if keep { None } else { version_p(p, C)? };
    let path = str_p(p, "path").or(str_p(p, "output"));
    let folder = str_p(p, "folder").map(str::trim).filter(|f| !f.is_empty());
    if path.is_none() && folder.is_none() && version.is_none() {
        return Err(bad(C, "pass `path` (file path or template), `folder` or `versionNumber`"));
    }
    // Version Number on a selection passes over its image sequences, which number their own files.
    // A selection of only sequences is refused.
    let single_files = ix.iter().any(|i| {
        let it = &s.project.render_queue[*i];
        module_p(s, *i, p, C).is_ok_and(|m| !module_ref(it, m).format.is_sequence())
    });
    let mut modules = Vec::with_capacity(ix.len());
    for i in &ix {
        let m = module_p(s, *i, p, C)?;
        let mut om = module_ref(&s.project.render_queue[*i], m).clone();
        let automatic = version_of_template(&om.output) == Version::Automatic;
        let out = match (folder, path) {
            (Some(f), _) => Some(in_folder(&om.output, f)),
            (None, Some(path)) => Some(path.to_string()),
            (None, None) => None,
        };
        if let Some(out) = out {
            apply_output(&mut om, &s.project.render_templates, None, &json!({"output": out}), C, None)?;
        }
        // After the path: a picked `Comp_r3.mp4` with `versionNumber: true` keeps one ending.
        // An image sequence numbers its own files and keeps none.
        let version = match version {
            _ if keep => (automatic && !om.format.is_sequence()).then_some(Version::Automatic),
            Some(v) if v != Version::Off && om.format.is_sequence() && single_files => None,
            v => v,
        };
        if let Some(version) = version {
            apply_version(&mut om, version, C)?;
        }
        modules.push((*i, m, om));
    }
    s.edit("Output To", None, |proj, _| {
        for (i, m, om) in modules {
            let it = &mut proj.render_queue[i];
            *module_mut(it, m) = om;
            requeue(it);
        }
        Ok(())
    })?;
    Ok(items_json(s, p, &ix))
}

/// The item, or every one of `items` in queue order, to `to`: the 1-based position the (first)
/// moved item takes.
fn move_item(s: &mut Session, p: &Value) -> Result<Value> {
    let ix = item_indices(s, p, "renderQueue.move")?;
    let to = uint_p(p, "to")?.ok_or_else(|| bad("renderQueue.move", "pass `to` (1-based position)"))?;
    let rest = s.project.render_queue.len().saturating_sub(ix.len());
    let at = usize::try_from(to).unwrap_or(usize::MAX).clamp(1, rest + 1) - 1;
    s.edit("Reorder Render Queue", None, |proj, _| {
        let mut moved = Vec::with_capacity(ix.len());
        for i in ix.iter().rev() {
            moved.push(proj.render_queue.remove(*i));
        }
        moved.reverse();
        for (k, it) in moved.into_iter().enumerate() {
            proj.render_queue.insert(at + k, it);
        }
        Ok(())
    })?;
    Ok(json!({"index": at + 1}))
}

fn duplicate(s: &mut Session, p: &Value) -> Result<Value> {
    let i = item_index(s, p, "renderQueue.duplicate")?;
    let id = s.edit("Duplicate Render Item", None, |proj, _| {
        let mut it = proj.render_queue[i].clone();
        it.id = proj.render_queue.iter().map(|i| i.id).max().unwrap_or(0) + 1;
        it.render = true;
        it.status = RenderStatus::Queued;
        it.started = None;
        it.render_time = None;
        it.last_output = None;
        it.last_timing = None;
        it.last_outputs.clear();
        let id = it.id;
        proj.render_queue.insert(i + 1, it);
        Ok(id)
    })?;
    Ok(json!({"item": id, "index": i + 2}))
}

fn preflight(s: &mut Session, p: &Value) -> Result<Value> {
    not_rendering(s).map_err(EngineError::Other)?;
    // A finished but unpolled worker can still have queue and post-render edits.
    // Leave those to the normal polling path, never apply edits from a dry run.
    if s.render_job.is_some() {
        return Err(EngineError::Other("Read renderQueue.progress to finish the previous render before checking the queue".into()));
    }
    let allow_missing = match p.get("allowMissing") {
        // `null` is unset, as for `renderQueue.render` over MCP: the strict check.
        None | Some(Value::Null) => false,
        Some(Value::Bool(allow)) => *allow,
        Some(_) => return Err(bad("renderQueue.preflight", "allowMissing must be a boolean")),
    };
    let exporter = s.exporter.as_ref().ok_or_else(|| EngineError::Other("export is not available in this build".into()))?;
    let plan = s.render_plan(&exporter.formats(), allow_missing).map_err(EngineError::Other)?;
    let outputs: Vec<_> = plan
        .items
        .iter()
        .flatten()
        .map(|o| {
            let comp = s.project.comp(o.item.comp);
            let sequence = o.item.output.format.is_sequence();
            json!({
                "item": o.item.id, "module": o.module, "segment": o.segment, "path": o.path,
                "sequence": sequence, "frames": comp.map(|c| o.item.settings.frame_count(c)),
                "firstFrame": comp.filter(|_| sequence).map(|c| o.item.settings.first_frame(c)),
            })
        })
        .collect();
    let problems: Vec<_> = plan.problems.iter().map(|(id, status)| json!({"item": id, "status": status, "statusLabel": status.label()})).collect();
    Ok(json!({"ready": !outputs.is_empty() && problems.is_empty(), "allowMissing": allow_missing, "outputs": outputs, "problems": problems}))
}

fn render(s: &mut Session, p: &Value) -> Result<Value> {
    let wait = b_p(p, "wait").unwrap_or(true);
    // Absent: the engine renders anyway. A value that is not true or false is refused: it must
    // not read as "allowed".
    let allow_missing = match p.get("allowMissing") {
        None => true,
        Some(Value::Bool(allow)) => *allow,
        Some(other) => return Err(bad("renderQueue.render", format!("allowMissing is true or false, not {other}"))),
    };
    // Settings ▸ Project ▸ Auto-Save ▸ Save When Starting Render Queue.
    if s.prefs.auto_save.enabled
        && s.prefs.auto_save.save_on_render_start
        && s.is_dirty()
        && let Err(e) = s.autosave_now()
    {
        log::warn!("{e}");
    }
    let queued: std::collections::HashSet<u64> = s.project.render_queue.iter().filter(|i| i.is_queued()).map(|i| i.id).collect();
    let ids = s.start_render_with(wait, allow_missing).map_err(EngineError::Other)?;
    // Report every preflight refusal, including an unresolved output in a
    // partly runnable queue. Otherwise clients can mistake it for full success.
    let items: Vec<Value> = s
        .project
        .render_queue
        .iter()
        .enumerate()
        .filter(|(_, i)| ids.contains(&i.id) || (queued.contains(&i.id) && matches!(i.status, RenderStatus::Failed(_) | RenderStatus::NeedsOutput)))
        .map(|(k, i)| item_json(s, i, k))
        .collect();
    let mut reply = json!({"rendering": s.is_rendering()});
    reply["items"] = Value::Array(items);
    Ok(reply)
}

fn pause_enabled(s: &Session, pause: bool) -> std::result::Result<(), String> {
    s.render_job.as_ref().ok_or("not rendering")?.can_pause(pause)
}

fn request_pause(s: &Session, pause: bool) -> Result<Value> {
    let job = s.render_job.as_ref().ok_or_else(|| EngineError::Other("not rendering".into()))?;
    job.request_pause(pause).map_err(EngineError::Other)?;
    Ok(json!({"pauseRequested":pause}))
}

fn stop(s: &mut Session, _: &Value) -> Result<Value> {
    Ok(json!({"stopped": s.stop_render()}))
}

fn poll_render_query(s: &mut Session) {
    // The suspended script's frontend applies post-render edits before resuming it. A
    // control inspection must not apply those edits while the undo-group guard is active.
    if s.script_ui.render_host.is_none() {
        s.poll_render();
    } else {
        s.drain_remote_render();
    }
}

fn list(s: &mut Session, _: &Value) -> Result<Value> {
    poll_render_query(s);
    let items: Vec<Value> = s.project.render_queue.iter().enumerate().map(|(k, i)| item_json(s, i, k)).collect();
    let mut reply = json!({"rendering": s.is_rendering(), "progress": s.render_progress()});
    reply["items"] = Value::Array(items);
    Ok(reply)
}

fn progress(s: &mut Session, _: &Value) -> Result<Value> {
    poll_render_query(s);
    if let Some(p) = s.render_progress().filter(|p| !p.finished) {
        let stage = if s.render_job.as_ref().is_some_and(|job| job.shared.cancel.load(std::sync::atomic::Ordering::Relaxed)) {
            "Stopping"
        } else if p.paused {
            "Paused"
        } else if p.pause_requested {
            "Pausing"
        } else if p.total > 0 && p.done >= p.total {
            "FramesComplete"
        } else if p.total == 0 {
            "Starting"
        } else {
            "Rendering"
        };
        return Ok(json!({
            "rendering": true,
            "stage": stage,
            "module": p.module,
            "segment": p.segment,
            "item": p.current,
            "compName": p.comp_name,
            "output": p.output,
            "framesDone": p.done,
            "framesTotal": p.total,
            "percent": p.frame_fraction() * 100.0,
            "fps": (p.total > 0 && p.done > 0 && p.output_elapsed > 0.0).then_some(p.done as f64 / p.output_elapsed),
            "elapsed": p.elapsed,
            "itemElapsed": p.item_elapsed,
            "remaining": p.remaining,
            "itemsDone": p.items_done,
            "itemsTotal": p.items_total,
        }));
    }
    let last =
        s.last_render_outcome().map(|item| json!({"item": item.id, "status": item.status, "statusLabel": item.status.label(), "renderTime": item.seconds}));
    Ok(json!({"rendering": false, "lastItem": last}))
}

fn formats(s: &mut Session, _: &Value) -> Result<Value> {
    let avail = s.exporter.as_ref().map(|e| e.formats()).unwrap_or_default();
    let v: Vec<Value> = OutputFormat::ALL
        .iter()
        .map(|f| {
            json!({
                "id": format!("{f:?}"),
                "label": f.label(),
                "extension": f.extension(),
                "sequence": f.is_sequence(),
                "bitDepths": f.bit_depths(),
                "alpha": f.supports_alpha(),
                "audio": f.supports_audio(),
                "available": avail.contains(f),
            })
        })
        .collect();
    use effectcraft_project::render_queue::{CodecProfile, VideoCodecOptions};
    let level = |l: &u8| format!("{}.{}", l / 10, l % 10);
    Ok(json!({
        "formats": v,
        "proresProfiles": ProResProfile::ALL.iter().map(|p| p.label()).collect::<Vec<_>>(),
        "exrCompressions": ExrCompression::ALL.iter().map(|c| json!({"id": c.name(), "label": c.label(), "lossyHalf": c.is_lossy(ExrBitDepth::Half), "lossyFloat": c.is_lossy(ExrBitDepth::Float)})).collect::<Vec<_>>(),
        "exrBitDepths": ExrBitDepth::ALL.iter().map(|d| d.name()).collect::<Vec<_>>(),
        "codecProfiles": CodecProfile::ALL.iter().map(|p| p.label()).collect::<Vec<_>>(),
        "hevcLevels": VideoCodecOptions::HEVC_LEVELS.iter().map(level).collect::<Vec<_>>(),
        "av1Levels": VideoCodecOptions::AV1_LEVELS.iter().map(level).collect::<Vec<_>>(),
        "webmCodecs": ["vp9", "av1"],
        "aacKbpsPerChannel": AAC_KBPS_PER_CHANNEL,
        "opusSampleRate": OPUS_RATE,
        "webmBitDepths": {"vp9": [8], "av1": OutputFormat::Av1.bit_depths()},
        "opusApplications": ["audio", "voice"],
    }))
}

/// `item?|index?`, else the last item (the queue's newest entry).
fn item_or_last(s: &Session, p: &Value, cmd: &str) -> Result<usize> {
    if p.get("item").is_some() || p.get("index").is_some() {
        return item_index(s, p, cmd);
    }
    s.project.render_queue.len().checked_sub(1).ok_or_else(|| bad(cmd, "the render queue is empty"))
}

/// Composition ▸ Add Output Module: another output module on a render item (the same frames are
/// encoded once more).
fn add_output_module(s: &mut Session, p: &Value) -> Result<Value> {
    let i = item_or_last(s, p, "render.addOutputModule")?;
    let it = &s.project.render_queue[i];
    let n = it.extra_outputs.len() + 2;
    let mut om = it.output.clone();
    if let Some(f) = str_p(p, "format") {
        let f = OutputFormat::from_name(f).ok_or_else(|| bad("render.addOutputModule", FORMATS))?;
        om = OutputModule::for_format(f);
    }
    if str_p(p, "output").is_none() && str_p(p, "path").is_none() {
        // Same name with a module suffix so the files don't collide. With Version Number the
        // suffix goes before the version ending: the name must still end in it.
        om.output = if om.output.contains(effectcraft_project::output_version::VERSION_TOKEN) {
            effectcraft_project::render_queue::numbered_template(&om.output, n as u32)
        } else {
            match om.output.rfind('.') {
                Some(dot) => format!("{}_{n}{}", &om.output[..dot], &om.output[dot..]),
                None => format!("{}_{n}", om.output),
            }
        };
    }
    apply_output(&mut om, &s.project.render_templates, s.state.region_of_interest, p, "render.addOutputModule", None)?;
    s.edit("Add Output Module", None, |proj, _| {
        let it = &mut proj.render_queue[i];
        it.extra_outputs.push(om);
        requeue(it);
        Ok(())
    })?;
    let mut v = item_json(s, &s.project.render_queue[i], i);
    v["module"] = json!(n);
    Ok(v)
}

/// Composition ▸ Pre-render…: queue the comp with a lossless-with-alpha module whose post-render
/// action imports the result and replaces the comp's uses.
fn pre_render(s: &mut Session, p: &Value) -> Result<Value> {
    let cid = s.comp_for_queue(p)?;
    let mut it = RenderQueueItem::new(0, cid);
    let templates = s.project.render_templates.clone();
    it.settings = templates.default_render_settings(TemplateSlot::PreRender);
    it.output = templates.default_output_module(TemplateSlot::PreRender);
    it.output.output = "[compName]_prerender.[fileExtension]".into();
    apply_output(&mut it.output, &templates, s.state.region_of_interest, p, "render.preRender", None)?;
    if str_p(p, "output").or(str_p(p, "path")).is_none() {
        s.avoid_sources(&mut it);
    }
    it.post_render = PostRenderAction::ImportAndReplace;
    let id = s.edit("Pre-render", None, |proj, _| {
        it.id = proj.render_queue.iter().map(|i| i.id).max().unwrap_or(0) + 1;
        let id = it.id;
        proj.render_queue.push(it);
        Ok(id)
    })?;
    let idx = s.project.render_queue.len() - 1;
    let mut v = item_json(s, &s.project.render_queue[idx], idx);
    v["item"] = json!(id);
    Ok(v)
}

/// Composition ▸ Save Current Preview…: render the work area of the comp straight to a movie file.
fn save_current_preview(s: &mut Session, p: &Value) -> Result<Value> {
    let path = str_p(p, "path").ok_or_else(|| bad("render.saveCurrentPreview", "missing `path`"))?.to_string();
    let cid = comp_id(s, p)?;
    let format = OutputFormat::from_path(&path).unwrap_or(OutputFormat::H264);
    let exporter = s.exporter.clone().ok_or_else(|| EngineError::Other("export is not available in this build".into()))?;
    if !exporter.formats().contains(&format) {
        return Err(EngineError::Other(format!("{} export is not available", format.label())));
    }
    let mut item = RenderQueueItem::new(0, cid);
    item.output = OutputModule::for_format(format);
    item.output.output = path.clone();
    let preview = crate::render_queue::PlannedOutput { item: item.clone(), path: path.clone(), module: 1, segment: 1 };
    if let Some(refusal) = s.check_outputs(&[vec![preview]]).first() {
        return Err(EngineError::Other(refusal.reason.clone()));
    }
    let job = crate::ExportJob {
        strict_footage: false,
        stop: None,
        project: &s.project,
        footage: s.footage.as_ref(),
        expr: s.expr.as_deref(),
        staged_timeline: false,
        accel: s.accel.as_deref(),
        item: &item,
        path: &path,
        storage: s.storage_quota.as_deref(),
        label: "Save Current Preview".into(),
        nested_switches: s.prefs.general.switches_affect_nested_comps,

        caches: None,
        renderer: None,
        object_matte_warning: None,
        gpu_frames: s.prefs.memory.gpu_frames(),
        cache_budget: Some(s.export_cache_budget()),
    };
    let r = exporter.export(&job, &mut |_, _| true).map_err(EngineError::Other)?;
    s.toast(format!("Saved preview to {}", r.path));
    Ok(serde_json::to_value(&r).unwrap_or_default())
}

// ---------------------------------------------------------------- templates (Edit ▸ Templates)

fn kind_p(p: &Value, cmd: &str) -> Result<TemplateKind> {
    str_p(p, "kind").and_then(TemplateKind::parse).ok_or_else(|| bad(cmd, "kind: renderSettings|outputModule"))
}

fn name_p<'a>(p: &'a Value, cmd: &str) -> Result<&'a str> {
    str_p(p, "name").map(str::trim).filter(|n| !n.is_empty()).ok_or_else(|| bad(cmd, "pass `name`"))
}

/// Templates as JSON (lists, built-in flags, defaults per slot).
fn templates_json(t: &RenderTemplates) -> Value {
    let rs: Vec<Value> = t
        .render_settings_list()
        .iter()
        .map(|r| json!({"name": r.name, "builtin": RenderTemplates::is_builtin(TemplateKind::RenderSettings, &r.name), "settings": r}))
        .collect();
    let om: Vec<Value> = t
        .output_module_list()
        .iter()
        .map(|m| {
            let mut module = json!(m);
            report_audio(m, &mut module);
            json!({"name": m.name, "builtin": RenderTemplates::is_builtin(TemplateKind::OutputModule, &m.name), "summary": format!("{} · {}", m.format.label(), m.channels.label()), "module": module})
        })
        .collect();
    let slots = |k: TemplateKind| -> Value {
        TemplateSlot::ALL.iter().map(|sl| (format!("{sl:?}"), json!(t.default_name(k, *sl)))).collect::<serde_json::Map<String, Value>>().into()
    };
    json!({
        "renderSettings": rs,
        "outputModules": om,
        "defaults": {"renderSettings": slots(TemplateKind::RenderSettings), "outputModules": slots(TemplateKind::OutputModule)},
        "slots": TemplateSlot::ALL.iter().map(|sl| json!({"id": format!("{sl:?}"), "label": sl.label()})).collect::<Vec<_>>(),
        "resizePresets": RESIZE_PRESETS.iter().map(|(n, w, h)| json!({"name": n, "width": w, "height": h})).collect::<Vec<_>>(),
    })
}

fn templates(s: &mut Session, _: &Value) -> Result<Value> {
    Ok(templates_json(&s.project.render_templates))
}

/// Save a template: from an item's settings (`item`/`index`, `module`), or the slot default,
/// adjusted by `params` (the same keys as setRenderSettings / setOutputModule).
fn save_template(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "renderQueue.saveTemplate";
    let kind = kind_p(p, C)?;
    let name = name_p(p, C)?.to_string();
    if name.eq_ignore_ascii_case("custom") {
        return Err(bad(C, "“Custom” is reserved"));
    }
    let item = if p.get("item").is_some() || p.get("index").is_some() { Some(item_index(s, p, C)?) } else { None };
    let params = p.get("params").cloned().unwrap_or(Value::Null);
    let from = str_p(p, "from");
    let mut t = s.project.render_templates.clone();
    match kind {
        TemplateKind::RenderSettings => {
            let mut rs = match (item, from) {
                (Some(i), _) => s.project.render_queue[i].settings.clone(),
                (None, Some(f)) => t.render_settings(f).ok_or_else(|| bad(C, format!("no Render Settings template “{f}”")))?,
                (None, None) => t.default_render_settings(TemplateSlot::Movie),
            };
            if params.is_object() {
                apply_settings(&mut rs, &t, &params, C)?;
            }
            t.save_render_settings(&name, rs);
        }
        TemplateKind::OutputModule => {
            let mut om = match (item, from) {
                (Some(i), _) => module_ref(&s.project.render_queue[i], module_p(s, i, p, C)?).clone(),
                (None, Some(f)) => t.output_module(f).ok_or_else(|| bad(C, format!("no Output Module template “{f}”")))?,
                (None, None) => t.default_output_module(TemplateSlot::Movie),
            };
            if params.is_object() {
                apply_output(&mut om, &t, s.state.region_of_interest, &params, C, None)?;
            }
            // Templates name files after the composition, not a particular path.
            om.output = if om.format.is_sequence() { DEFAULT_SEQUENCE_TEMPLATE } else { DEFAULT_TEMPLATE }.into();
            t.save_output_module(&name, om);
        }
    }
    s.edit("Save Template", None, |proj, _| {
        proj.render_templates = t;
        Ok(())
    })?;
    Ok(json!({"saved": name, "templates": templates_json(&s.project.render_templates)}))
}

fn delete_template(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "renderQueue.deleteTemplate";
    let kind = kind_p(p, C)?;
    let name = name_p(p, C)?.to_string();
    let mut t = s.project.render_templates.clone();
    t.delete(kind, &name).map_err(|e| bad(C, e))?;
    s.edit("Delete Template", None, |proj, _| {
        proj.render_templates = t;
        Ok(())
    })?;
    Ok(json!({"deleted": name}))
}

fn set_template_default(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "renderQueue.setTemplateDefault";
    let kind = kind_p(p, C)?;
    let slot = str_p(p, "slot").and_then(TemplateSlot::parse).ok_or_else(|| bad(C, "slot: movie|still|preRender|movieProxy|stillProxy"))?;
    let name = name_p(p, C)?.to_string();
    let mut t = s.project.render_templates.clone();
    t.set_default(kind, slot, &name).map_err(|e| bad(C, e))?;
    s.edit("Template Default", None, |proj, _| {
        proj.render_templates = t;
        Ok(())
    })?;
    Ok(json!({"slot": format!("{slot:?}"), "name": name}))
}

/// Apply templates to an item, or every one of `items`: `renderSettings` and/or `outputModule`
/// (to `module`). Each Output Module keeps its output name.
fn apply_template(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "renderQueue.applyTemplate";
    let ix = item_indices(s, p, C)?;
    let t = s.project.render_templates.clone();
    let rs = match str_p(p, "renderSettings") {
        Some(n) => Some(t.render_settings(n).ok_or_else(|| bad(C, format!("no Render Settings template “{n}”")))?),
        None => None,
    };
    let tpl = match str_p(p, "outputModule") {
        Some(n) => Some(t.output_module(n).ok_or_else(|| bad(C, format!("no Output Module template “{n}”")))?),
        None => None,
    };
    if rs.is_none() && tpl.is_none() {
        return Err(bad(C, "pass `renderSettings` and/or `outputModule` (template names)"));
    }
    let mut modules = Vec::with_capacity(ix.len());
    for i in &ix {
        let m = module_p(s, *i, p, C)?;
        let om = tpl.as_ref().map(|tpl| {
            let mut om = module_ref(&s.project.render_queue[*i], m).clone();
            apply_om_template(&mut om, tpl);
            om
        });
        modules.push((*i, m, om));
    }
    s.edit("Apply Template", None, |proj, _| {
        for (i, m, om) in modules {
            let it = &mut proj.render_queue[i];
            if let Some(rs) = &rs {
                it.settings = rs.clone();
            }
            if let Some(om) = om {
                *module_mut(it, m) = om;
            }
            requeue(it);
        }
        Ok(())
    })?;
    Ok(items_json(s, p, &ix))
}

fn set_log(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "renderQueue.setLog";
    let ix = item_indices(s, p, C)?;
    let log = enum_p(p, "log", C, RenderLog::parse, "errorsOnly|plusSettings|plusPerFrameInfo")?.ok_or_else(|| bad(C, "pass `log`"))?;
    s.edit("Render Queue: Log", None, |proj, _| {
        for i in &ix {
            proj.render_queue[*i].log = log;
        }
        Ok(())
    })?;
    Ok(items_json(s, p, &ix))
}

fn set_notify(s: &mut Session, p: &Value) -> Result<Value> {
    let on = b_p(p, "notify").or(b_p(p, "value")).unwrap_or(!s.project.render_prefs.notify);
    s.edit("Render Queue: Notify", None, |proj, _| {
        proj.render_prefs.notify = on;
        Ok(())
    })?;
    Ok(json!({"notify": on}))
}

fn set_overflow(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "renderQueue.setOverflowFolders";
    let folders: Vec<String> = match p.get("folders") {
        Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).map(str::trim).filter(|f| !f.is_empty()).map(String::from).collect(),
        Some(Value::Null) | None => vec![],
        _ => return Err(bad(C, "folders: [path, …]")),
    };
    s.edit("Storage Overflow Folders", None, |proj, _| {
        proj.render_prefs.overflow_folders = folders.clone();
        Ok(())
    })?;
    Ok(json!({"folders": s.project.render_prefs.overflow_folders}))
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            "renderQueue.add",
            "Add to Render Queue",
            ["Composition"],
            ["Cmd+M", "Cmd+Shift+/"],
            "{comp?: id|name, comps?: [id|name, …] (one item each, one undo step), template?: Render Settings template, format?: h264|hevc|av1|prores|uncompressed|webm|png|jpeg|tiff|exr|tga|gif|wav|aiff, output?: path|template, versionNumber?: true|false|1-9999 (version ending on the file name; true: each render takes the next free number), log?: errorsOnly|plusSettings|plusPerFrameInfo, quality?: best|draft|1-100 (jpeg, webm), resolution?: full|half|third|quarter|scale, proxyUse?, effects?, solo?, guideLayers?, colorDepth?, frameBlending?, fieldRender?, pulldown?, motionBlur?, timeSpan?: workArea|comp|custom, start?: s, end?: s, duration?: s, frameRate?: fps|null, skipExisting?: bool, storageOverflow?: bool, channels?: rgb|rgba|alpha, color?, bitrate?: kbps, h264Preset?: speed|balanced|quality, webmBitrate?, keyframeInterval?, proresProfile?, exrCompression?, stillBitDepth?, exrBitDepth?, profile?, level?, rateControl?, webmCodec?, audioBitrate?: WebM Opus kbps, opusApplication?, crop?, resize?, audio?: auto|on|off, sampleRate?: Hz (WebM fixed at 48000), audioChannels?, audioFormat?, loop?: bool (values as in setRenderSettings / setOutputModule)}",
            can_add,
            add
        ),
        cmd!("renderQueue.remove", "Remove from Render Queue", [], None, "{item?: id, index?: n, items?: [id, …]}", has_items, remove),
        cmd!(
            "renderQueue.setRender",
            "Render Queue: Render Checkbox",
            [],
            None,
            "{item?|index?|items?: [id, …], render?: bool (toggles the first)}",
            has_items,
            set_render
        ),
        cmd!(
            "renderQueue.setRenderSettings",
            "Render Settings...",
            [],
            None,
            "{item?|index?|items?: [id, …], template?: name, quality?: best|draft, resolution?: full|half|third|quarter|scale, proxyUse?: current|all|comp|none, effects?: current|allOn|allOff, solo?: current|allOff, guideLayers?: current|allOff, colorDepth?: current|8|16|32, frameBlending?: current|onForChecked|offForAll, fieldRender?: off|upper|lower, pulldown?: off|WSSWW|SSWWW|SWWWS|WWWSS|WWSSW, motionBlur?: bool|current|onForChecked|offForAll, timeSpan?: workArea|comp|custom, start?: s, end?: s, duration?: s, frameRate?: fps|null, skipExisting?: bool, storageOverflow?: bool}",
            has_items,
            set_render_settings
        ),
        cmd!(
            "renderQueue.setOutputModule",
            "Output Module Settings...",
            [],
            None,
            "{item?|index?|items?: [id, …], module?: n (1 = first), template?: name, format?: h264|hevc|av1|prores|uncompressed|webm|png|jpeg|tiff|exr|tga|gif|wav|aiff, channels?: rgb|rgba|alpha, color?: straight|premultiplied, quality?: 1-100, bitrate?: kbps, h264Preset?: speed|balanced|quality, webmBitrate?: bool, keyframeInterval?: frames (0 = auto), proresProfile?: proxy|lt|standard|hq|4444|4444xq, exrCompression?: none|rle|zips|zip|piz|pxr24|b44|b44a|dwaa|dwab (OpenEXR, scan lines; default zip; lossy: pxr24 on float, b44/b44a on half, dwaa/dwab), stillBitDepth?: 8|16 (PNG or TIFF, default 8), exrBitDepth?: half|float (OpenEXR; default float), profile?: main|main10 (HEVC/AV1), level?: auto|4.1, rateControl?: bitrate|quality, webmCodec?: vp9|av1, audioBitrate?: WebM Opus kbps, opusApplication?: audio|voice, crop?: bool|{useRoi?, roi?, top?, left?, bottom?, right?}, cropTop?, cropLeft?, cropBottom?, cropRight?, resize?: bool|{preset?, width?, height?, lockAspect?, quality?: low|high}, resizeWidth?, resizeHeight?, postRenderAction?: none|import|importAndReplace|setProxy, audio?: auto|on|off, sampleRate?: Hz (WebM fixed at 48000), audioChannels?: mono|stereo, audioFormat?: 16|24|32, loop?: bool, output?}",
            has_items,
            set_output_module
        ),
        cmd!(
            "renderQueue.setOutput",
            "Output To...",
            [],
            None,
            "{item?|index?|items?: [id, …], module?: n, path?: file path or template like [compName].[fileExtension], folder?: folder (each output keeps its file name), versionNumber?: true|false|1-9999 (version ending on the file name, as in Name_r2; true: each render takes the next free number; \"keep\" with path: each item on the automatic number stays on it; image sequences among several items are passed over)}",
            has_items,
            set_output
        ),
        cmd!(
            "render.addOutputModule",
            "Add Output Module",
            ["Composition"],
            None,
            "{item?|index? (default: the last item), format?, output?, channels?, quality?, bitrate?, h264Preset?, proresProfile?, exrCompression?, exrBitDepth?, stillBitDepth?, audio?}",
            has_items,
            add_output_module
        ),
        cmd!("render.preRender", "Pre-render...", ["Composition"], None, "{comp?, output?: path|template, format?}", can_add, pre_render),
        cmd!("render.saveCurrentPreview", "Save Current Preview...", ["Composition"], None, "{comp?, path}", has_comp, save_current_preview),
        cmd!(
            "renderQueue.move",
            "Move in Render Queue",
            [],
            None,
            "{item?|index?|items?: [id, …], to: n (1-based; the moved items stay together)}",
            has_items,
            move_item
        ),
        cmd!("renderQueue.duplicate", "Duplicate Render Item", [], None, "{item?|index?}", has_items, duplicate),
        cmd!(
            "renderQueue.render",
            "Render",
            [],
            None,
            "{wait?: bool (default true; the UI renders in the background), allowMissing?: bool (default true; false refuses an item whose footage is missing or unreadable; MCP and the CLI default to false)}",
            has_queued,
            render
        ),
        cmd!("renderQueue.pause", "Pause Rendering", [], None, "{}", |s| pause_enabled(s, true), |s, _| request_pause(s, true)),
        cmd!("renderQueue.resume", "Resume Rendering", [], None, "{}", |s| pause_enabled(s, false), |s, _| request_pause(s, false)),
        cmd!("renderQueue.stop", "Stop Rendering", [], None, "{}", rendering, stop),
        query!("renderQueue.preflight", "Check Render Queue", "{allowMissing?: bool (default false)}", preflight),
        query!("renderQueue.list", "Render Queue Items", "{}", list),
        query!("renderQueue.progress", "Render Queue Progress", "{}", progress),
        query!("renderQueue.templates", "Render Templates", "{}", templates),
        cmd!(
            "renderQueue.saveTemplate",
            "Save Template...",
            [],
            None,
            "{kind: renderSettings|outputModule, name, item?|index? (save from this item), from?: template to copy, module?, params?: {setRenderSettings / setOutputModule keys}}",
            always,
            save_template
        ),
        cmd!("renderQueue.deleteTemplate", "Delete Template", [], None, "{kind: renderSettings|outputModule, name}", always, delete_template),
        cmd!(
            "renderQueue.setTemplateDefault",
            "Set Template Default",
            [],
            None,
            "{kind: renderSettings|outputModule, slot: movie|still|preRender|movieProxy|stillProxy, name}",
            always,
            set_template_default
        ),
        cmd!(
            "renderQueue.applyTemplate",
            "Apply Template",
            [],
            None,
            "{item?|index?|items?: [id, …], renderSettings?: template name, outputModule?: template name, module?: n}",
            has_items,
            apply_template
        ),
        cmd!(
            "renderQueue.setLog",
            "Render Queue: Log",
            [],
            None,
            "{item?|index?|items?: [id, …], log: errorsOnly|plusSettings|plusPerFrameInfo}",
            has_items,
            set_log
        ),
        cmd!("renderQueue.setNotify", "Notify When Done", [], None, "{notify?: bool (toggles)}", always, set_notify),
        cmd!(
            "renderQueue.setOverflowFolders",
            "Storage Overflow Folders",
            [],
            None,
            "{folders: [path, …] (used in order when the output volume is full)}",
            always,
            set_overflow
        ),
        query!("renderQueue.formats", "Output Formats", "{}", formats),
    ]
}
