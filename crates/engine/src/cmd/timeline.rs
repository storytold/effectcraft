//! Premiere Pro interop (`effectcraft-interchange`): File ▸ Import ▸ Timeline Interchange File…
//! and File ▸ Export ▸ Adobe Premiere Pro Project…, through the public
//! interchange formats Premiere reads and writes. Export writes Final Cut Pro XML (`.xml`) by
//! default, which Premiere Pro imports (File ▸ Import); FCPXML, OpenTimelineIO and EDL on request.
//! The native `.prproj` format has no public specification and is not read or written.

use std::collections::HashMap;
use std::sync::Arc;

use effectcraft_interchange::{ExportOptions, ImportOptions, PrecompMode, PrerenderMode, Prerendered, TimelineFormat};
use effectcraft_project::render_queue::{AudioOutput, Channels, OutputFormat, OutputModule, ProResProfile, RenderQueueItem, TimeSpan};
use effectcraft_project::{ItemId, LayerId, LayerSource, Project};
use serde_json::{Value, json};

use super::{CommandSpec, always, b_p, bad, comp_id, f_p, has_comp, str_p};
use crate::jobs::TaskCtl;
use crate::{EngineError, Exporter, Result, Session, cmd};

mod staging;

fn format_p(p: &Value, cmd: &str) -> Result<Option<TimelineFormat>> {
    match str_p(p, "format") {
        None | Some("") | Some("auto") => Ok(None),
        Some(f) => TimelineFormat::parse(f).map(Some).ok_or_else(|| bad(cmd, format!("unknown format `{f}` (xml, fcpxml, otio, edl, aaf, omf)"))),
    }
}

fn import_timeline(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "file.importTimeline";
    let path = str_p(p, "path").ok_or_else(|| bad(CMD, "missing `path`"))?.to_string();
    if path.to_ascii_lowercase().ends_with(".prproj") {
        return Err(bad(
            CMD,
            "native Premiere Pro projects (.prproj) are not supported: in Premiere Pro use File ▸ Export ▸ Final Cut Pro XML… and import the .xml",
        ));
    }
    let format = format_p(p, CMD)?;
    let bytes = s.services.read_file(&path).map_err(|e| EngineError::Other(format!("cannot read {path}: {e}")))?;
    let fp = std::path::Path::new(&path);
    let opts = ImportOptions {
        base_dir: fp.parent().map(|d| d.to_string_lossy().to_string()).filter(|d| !d.is_empty()),
        name: fp.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "Timeline".into()),
        edl_frame_rate: f_p(p, "edlFrameRate"),
    };
    let importer = s.importer.clone();
    let services = s.services.clone();
    let rate = s.sequence_rate();
    let mut probe = move |m: &str| -> Option<effectcraft_project::Footage> {
        if !services.exists(m) {
            return None;
        }
        crate::sequence::probe_path(importer.as_deref()?, services.as_ref(), m, rate).ok()
    };
    let mut res = s.edit("Import Timeline", None, |proj, st| {
        let r = effectcraft_interchange::import(proj, &bytes, format, &opts, &mut probe).map_err(|e| EngineError::Other(e.to_string()))?;
        st.project_selection = r.comps.clone();
        Ok(r)
    })?;
    if let Some(c) = res.comps.first() {
        s.open_comp(*c);
    }
    if res.format == Some(TimelineFormat::Edl) {
        for warning in &mut res.warnings {
            if warning.starts_with("EDL has no frame rate") {
                *warning = warning.replace("ImportOptions::edl_frame_rate", "edlFrameRate");
            }
        }
    }
    let n = res.missing.len();
    s.toast(match n {
        0 => format!("Imported {}", opts.name),
        _ => format!("Imported {} ({n} missing file{})", opts.name, if n == 1 { "" } else { "s" }),
    });
    Ok(json!({
        "format": res.format.map(|f| f.id()),
        "folder": res.folder.0,
        "comps": res.comps.iter().map(|c| c.0).collect::<Vec<_>>(),
        "allComps": res.all_comps.iter().map(|c| c.0).collect::<Vec<_>>(),
        "items": res.items.iter().map(|c| c.0).collect::<Vec<_>>(),
        "missing": res.missing,
        "warnings": res.warnings,
    }))
}

/// File-name-safe text.
fn safe(s: &str) -> String {
    let t: String = s.chars().map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
    if t.is_empty() { "layer".into() } else { t }
}

/// A copy of the project where comp `cid` shows layer `lid` alone (cameras and lights kept, so 3D
/// layers render as they look in the comp).
fn isolate(project: &Project, cid: ItemId, lid: LayerId) -> Option<Project> {
    let mut q = project.clone();
    let c = q.comp_mut(cid)?;
    for l in &mut c.layers {
        if l.id == lid {
            l.switches.solo = false;
            l.switches.video = true;
        } else if !matches!(l.source, LayerSource::Camera | LayerSource::Light { .. }) {
            l.switches.video = false;
            l.switches.audio = false;
            l.switches.solo = false;
        }
    }
    Some(q)
}

/// What a pre-render needs from the session, so it can run on a background thread.
struct PrerenderCx {
    #[cfg(target_arch = "wasm32")]
    services: Arc<dyn crate::Services>,
    protected: crate::output_guard::Protected,
    exporter: Option<Arc<dyn Exporter>>,
    footage: Arc<dyn effectcraft_render::FootageSource>,
    expr: Option<Arc<dyn effectcraft_render::ExprHost>>,
    accel: Option<Arc<dyn effectcraft_render::Accelerator>>,
    nested_switches: bool,
    /// What each of a pre-render's two layer caches may hold (`Session::export_cache_budget`).
    cache_budget: usize,
}

/// The comp span a layer's movie renders: whole frames from its in point, at least one frame.
fn movie_span(comp: &effectcraft_project::Comp, l: &effectcraft_project::Layer) -> (effectcraft_time::Tick, effectcraft_time::Tick) {
    let start = comp.frame_rate.snap(l.in_point.max(effectcraft_time::Tick::ZERO));
    (start, l.out_point.min(comp.duration).max(start + comp.frame_duration()))
}

/// Descendant instances one required movie's check may visit before it gives up.
const COVERAGE_STEPS: usize = 1_000_000;

/// Whether a required movie's bake frames show the override it carries.
#[derive(Debug, PartialEq, Eq)]
enum Coverage {
    Reached,
    Missed,
    TooComplex,
}

/// A bake frame must sample the layer, its nested source and, for a parent movie,
/// the overridden descendant. An instance can be active at frame zero while its
/// source begins and ends between frames, and a source shown at every bake frame
/// can still hold its overridden layer only between them.
fn movie_samples_layer(
    cx: &PrerenderCx,
    project: &Project,
    cid: ItemId,
    l: &effectcraft_project::Layer,
    carriers: &std::collections::HashSet<(ItemId, LayerId)>,
    ctl: &TaskCtl,
) -> Coverage {
    let Some(comp) = project.comp(cid) else { return Coverage::Missed };
    let rate = comp.frame_rate;
    let (start, end) = movie_span(comp, l);
    let stop = end.min(comp.duration).min(l.out_point);
    let mut steps = COVERAGE_STEPS;
    let mut path = vec![cid];
    for frame in rate.frame_at(start)..=rate.frame_at(stop) {
        if ctl.cancelled() {
            return Coverage::Reached; // cancellation is handled by the caller
        }
        let t = rate.tick_of(frame);
        if t >= stop || !l.is_active_at(t) {
            continue;
        }
        match reaches_override(cx, project, cid, comp, l, t, carriers, &mut path, &mut steps) {
            Some(true) => return Coverage::Reached,
            Some(false) => {}
            None => return Coverage::TooComplex,
        }
    }
    Coverage::Missed
}

/// Whether instance `l` of comp `cid`, shown at comp time `t`, renders an overridden
/// instance: itself, or a carrier below it at the nested times the renderer draws
/// (remaps and expressions included). `None` once the step budget runs out.
#[allow(clippy::too_many_arguments)]
fn reaches_override(
    cx: &PrerenderCx,
    project: &Project,
    cid: ItemId,
    comp: &effectcraft_project::Comp,
    l: &effectcraft_project::Layer,
    t: effectcraft_time::Tick,
    carriers: &std::collections::HashSet<(ItemId, LayerId)>,
    path: &mut Vec<ItemId>,
    steps: &mut usize,
) -> Option<bool> {
    let LayerSource::Comp { item } = l.source else { return Some(false) };
    let Some(source) = project.comp(item) else { return Some(false) };
    // The renderer draws nothing for a comp nested in itself. Stop on any cycle.
    if path.contains(&item) {
        return Some(false);
    }
    // The renderer stops drawing beyond sixteen nested levels.
    if path.len() > 16 {
        return None;
    }
    let mut eval = effectcraft_render::EvalCtx::new(project, cid, comp, t);
    eval.expr = cx.expr.as_deref();
    eval.footage = Some(cx.footage.as_ref());
    let lt = eval.nested_time(l);
    if !source.covers(lt) {
        return Some(false);
    }
    if effectcraft_interchange::instance_overrides(project, l) {
        return Some(true);
    }
    // Frame Mix and Pixel Motion draw the nested frames on both sides of the sample.
    let mut samples = vec![lt];
    if comp.enable_frame_blending && l.switches.frame_blend != effectcraft_project::FrameBlend::Off {
        let (i, w) = effectcraft_render::frame_position(lt, source.frame_rate);
        if w > 1e-6 {
            samples = vec![source.frame_rate.tick_of(i), source.frame_rate.tick_of(i.saturating_add(1))];
        }
    }
    path.push(item);
    let mut found = Some(false);
    'walk: for st in samples {
        for child in &source.layers {
            if !carriers.contains(&(item, child.id)) || !child.is_active_at(st) {
                continue;
            }
            let Some(left) = steps.checked_sub(1) else {
                found = None;
                break 'walk;
            };
            *steps = left;
            match reaches_override(cx, project, item, source, child, st, carriers, path, steps) {
                Some(false) => {}
                other => {
                    found = other;
                    break 'walk;
                }
            }
        }
    }
    path.pop();
    found
}

/// Render one layer to ProRes 4444 with alpha over its in–out span; `progress` as the exporter's.
fn prerender(
    cx: &PrerenderCx,
    project: &Project,
    cid: ItemId,
    lid: LayerId,
    movie: &mut staging::Movie,
    progress: &mut dyn FnMut(u64, u64) -> bool,
) -> std::result::Result<Prerendered, String> {
    let exporter = cx.exporter.as_ref().ok_or("export is not available in this build")?;
    if !exporter.formats().contains(&OutputFormat::ProRes) {
        return Err("ProRes export is not available in this build".into());
    }
    let comp = project.comp(cid).ok_or("no composition")?;
    let l = comp.layer(lid).ok_or("no layer")?;
    let (start, end) = movie_span(comp, l);
    let q = isolate(project, cid, lid).ok_or("no composition")?;
    let mut item = RenderQueueItem::new(0, cid);
    item.settings.time_span = TimeSpan::Custom { start, end };
    item.output = OutputModule::for_format(OutputFormat::ProRes);
    item.output.channels = Channels::Rgba;
    item.output.prores_profile = ProResProfile::P4444;
    item.output.audio = AudioOutput::Off;
    let path = movie.path.as_str();
    item.output.output = path.to_string();
    let job = crate::ExportJob {
        project: &q,
        footage: cx.footage.as_ref(),
        expr: cx.expr.as_deref(),
        staged_timeline: true,
        accel: effectcraft_render::passes::for_blocking_export(cx.accel.as_deref()),
        item: &item,
        path,
        storage: None,
        label: format!("Pre-render {}", l.name),
        nested_switches: cx.nested_switches,

        caches: None,
        renderer: None,
        gpu_frames: None,
        cache_budget: Some(cx.cache_budget),
    };
    #[cfg(not(target_arch = "wasm32"))]
    let r = exporter.export(&job, progress)?;
    #[cfg(target_arch = "wasm32")]
    let r = {
        let (result, bytes) = exporter.timeline_movie(&job, progress)?;
        movie.bytes = bytes;
        result
    };
    Ok(Prerendered { path: r.path, width: comp.width, height: comp.height, frame_rate: comp.frame_rate, duration: end - start })
}

fn export_timeline(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "file.exportTimeline";
    let mut path = str_p(p, "path").ok_or_else(|| bad(CMD, "missing `path`"))?.to_string();
    let format = format_p(p, CMD)?.or_else(|| TimelineFormat::from_path(&path)).unwrap_or(TimelineFormat::Fcp7Xml);
    if TimelineFormat::from_path(&path).is_none() || path.to_ascii_lowercase().ends_with(".prproj") {
        if let Some(stem) = path.strip_suffix(".prproj").map(str::to_string) {
            path = stem;
        }
        path = format!("{path}.{}", format.extension());
    }
    s.refuse_export(&path)?;
    #[cfg(not(target_arch = "wasm32"))]
    if std::path::Path::new(&path).is_dir() {
        return Err(bad(CMD, "the timeline destination is a directory"));
    }
    let cid = comp_id(s, p)?;
    let prerender_mode = match str_p(p, "prerender") {
        None => match p.get("prerender").and_then(Value::as_bool) {
            Some(false) => PrerenderMode::None,
            _ => PrerenderMode::Unsupported,
        },
        Some(m) => PrerenderMode::parse(m).ok_or_else(|| bad(CMD, "prerender: none|unsupported|all"))?,
    };
    let precomps = match str_p(p, "precomps") {
        None | Some("nest") => PrecompMode::Nest,
        Some("prerender") => PrecompMode::Prerender,
        Some(_) => return Err(bad(CMD, "precomps: nest|prerender")),
    };
    let fp = std::path::Path::new(&path);
    let dir = fp.parent().map(|d| d.to_path_buf()).unwrap_or_default();
    let stem = fp.file_stem().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "Timeline".into());
    #[cfg(target_arch = "wasm32")]
    let stem = safe(&stem);
    let relative_to = Some(dir.to_string_lossy().to_string()).filter(|d| !d.is_empty());
    let opts = ExportOptions { format, prerender: prerender_mode, precomps, relative_to };
    let project = s.project.clone();
    let cx = PrerenderCx {
        #[cfg(target_arch = "wasm32")]
        services: s.services.clone(),
        protected: crate::output_guard::Protected::of(s),
        exporter: s.exporter.clone(),
        footage: s.footage.clone(),
        expr: s.expr.clone(),
        accel: s.accel.clone(),
        nested_switches: s.prefs.general.switches_affect_nested_comps,
        cache_budget: s.export_cache_budget(),
    };
    // The pre-renders can take minutes: with `background` (the export dialog) they run as a job
    // in Window ▸ Progress instead of with the window waiting (#2269).
    let wait = !b_p(p, "background").unwrap_or(false);
    s.spawn_task("exportTimeline", format!("Export {}", format.label()), wait, move |ctl| {
        let (bytes, mut result, staged) = export_timeline_work(&cx, &project, cid, &opts, &dir, &stem, ctl)?;
        if let Some(source) = cx.protected.find(std::path::Path::new(&path)) {
            return Err(source.refusal(&path, crate::output_guard::Use::Export));
        }
        result["path"] = json!(path);
        // The Finished list and completion toast use the same message. Keep
        // the sharing warning visible even if the output path is very long.
        let trimmed = result["hasTrimmedMedia"] == true;
        let completion = move |message: String| {
            if trimmed { format!("Check movies before sharing. They include frames outside the parent trims. {message}") } else { message }
        };
        result["toast"] = json!(completion(match format {
            TimelineFormat::Fcp7Xml => format!("Exported {path} (Final Cut Pro XML; import it in Premiere Pro with File ▸ Import)"),
            _ => format!("Exported {path} ({})", format.label()),
        }));
        Ok(Box::new(move |s: &mut Session| {
            s.refuse_export(&path)?;
            #[cfg(target_arch = "wasm32")]
            if !staged.is_empty() {
                let media = staged.into_iter().map(|movie| (movie.path, movie.bytes)).collect();
                let (archive, warning) =
                    s.services.write_timeline(&path, &bytes, media).map_err(|e| crate::EngineError::Other(format!("cannot write {path}: {e}")))?;
                result["archive"] = json!(archive);
                result["installedInTab"] = json!(warning.is_none());
                result["toast"] = if let Some(reason) = warning {
                    let message = format!("Keep {archive}. The ZIP was offered for download, but the files were not added to this tab. {reason}");
                    if let Some(warnings) = result["warnings"].as_array_mut() {
                        warnings.push(json!(message));
                    }
                    json!(completion(message))
                } else {
                    json!(completion(format!("Keep {archive}. The timeline and movies are available only in this tab until reload.")))
                };
                return Ok(result);
            }
            staging::commit(staged, s, &path, &bytes)?;
            Ok(result)
        }))
    })
}

/// Pre-render what the timeline can't represent, then build the timeline: its bytes and the
/// command's result (without `path`).
fn export_timeline_work(
    cx: &PrerenderCx,
    project: &Project,
    cid: ItemId,
    opts: &ExportOptions,
    dir: &std::path::Path,
    stem: &str,
    ctl: &TaskCtl,
) -> std::result::Result<(Vec<u8>, Value, Vec<staging::Movie>), String> {
    let mut pre: HashMap<(ItemId, LayerId), Prerendered> = HashMap::new();
    let mut rendered = vec![];
    let mut errors = vec![];
    let mut staged = vec![];
    #[cfg(target_arch = "wasm32")]
    let mut total = 0usize;
    let plan = effectcraft_interchange::try_plan_prerender(project, cid, opts).map_err(|e| e.to_string())?;
    if plan.len() > staging::MAX_MOVIES {
        return Err(format!("too many pre-render movies (limit {})", staging::MAX_MOVIES));
    }
    let carriers = if plan.is_empty() { Default::default() } else { effectcraft_interchange::override_carriers(project, cid) };
    let n = plan.len() as u64;
    let failure = |reason: String, files: &[String]| {
        if cfg!(target_arch = "wasm32") || files.is_empty() {
            reason
        } else {
            format!(
                "{reason}. Timeline not published. {} earlier pre-render(s) may remain, starting with {}. Check project references before deleting them",
                files.len(),
                files[0]
            )
        }
    };
    for (i, (c, l)) in (0u64..).zip(plan) {
        if ctl.cancelled() {
            return Err(crate::render_queue::CANCELLED.into());
        }
        let comp_name = project.item(c).map(|it| it.name.clone()).unwrap_or_default();
        let layer = project.comp(c).and_then(|cc| cc.layer(l)).ok_or("missing pre-render layer")?;
        let layer_name = &layer.name;
        let required = carriers.contains(&(c, l));
        // A staged movie without the overridden picture would pass as a successful bake.
        let coverage = if required { movie_samples_layer(cx, project, c, layer, &carriers, ctl) } else { Coverage::Reached };
        if coverage != Coverage::Reached && !ctl.cancelled() {
            let why = if coverage == Coverage::TooComplex {
                "its nested compositions are too deep or fragmented to check that a frame shows the overridden layer"
            } else {
                "no frame at the composition's frame rate samples both the layer and its overridden source"
            };
            return Err(failure(format!("cannot pre-render Essential Properties for {comp_name} ▸ {layer_name}: {why}"), &rendered));
        }
        if ctl.cancelled() {
            return Err(crate::render_queue::CANCELLED.into());
        }
        ctl.message(format!("Pre-render {layer_name}"));
        let file = dir.join(format!("{stem}_{}_{}_{}.mov", safe(&comp_name), safe(layer_name), l.0)).to_string_lossy().to_string();
        let mut movie = staging::Movie::new(&file, ctl).map_err(|e| failure(e, &rendered))?;
        // The native encoder writes to the staged path. The browser only
        // encodes to memory and checks its final name below.
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(source) = cx.protected.find(std::path::Path::new(&movie.path)) {
            let file = &movie.path;
            let reason = format!("{comp_name} ▸ {layer_name}: {}", source.refusal(file, crate::output_guard::Use::Export));
            if required {
                return Err(failure(reason, &rendered));
            }
            errors.push(reason);
            continue;
        }
        // Progress over all the layers, each one's frames a share of it.
        let mut progress = |done: u64, total: u64| ctl.progress(i * 1000 + done.saturating_mul(1000) / total.max(1), n * 1000);
        match prerender(cx, project, c, l, &mut movie, &mut progress) {
            Ok(mut r) => {
                #[cfg(target_arch = "wasm32")]
                {
                    total = total.saturating_add(movie.bytes.len());
                    if total > 256 << 20 {
                        return Err("timeline movies exceed 256 MiB. Export a shorter composition or use the desktop app".into());
                    }
                    movie.path = staging::browser_instance_path(&movie.path, &movie.bytes, |p| {
                        cx.services.exists(p) || cx.protected.find(std::path::Path::new(p)).is_some()
                    })?;
                }
                let file = movie.path.clone();
                // A downloaded archive has no browser storage prefix. The
                // document resolves its siblings relative to its own location.
                r.path = if cfg!(target_arch = "wasm32") { file.rsplit('/').next().unwrap_or(&file).to_owned() } else { file.clone() };
                rendered.push(file);
                pre.insert((c, l), r);
                staged.push(movie);
            }
            Err(_) if ctl.cancelled() => return Err(crate::render_queue::CANCELLED.into()),
            Err(e) if required => return Err(failure(format!("cannot pre-render Essential Properties for {comp_name} ▸ {layer_name}: {e}"), &rendered)),
            Err(e) => errors.push(format!("{comp_name} ▸ {layer_name}: {e}")),
        }
    }
    let out = effectcraft_interchange::export(project, cid, opts, &pre).map_err(|e| e.to_string())?;
    let mut warnings = out.warnings.clone();
    warnings.extend(errors.iter().map(|e| format!("pre-render failed: {e}")));
    let result = json!({
        "format": opts.format.id(),
        "bytes": out.bytes.len(),
        "sequences": out.sequences,
        "videoTracks": out.video_tracks,
        "audioTracks": out.audio_tracks,
        "clips": out.clips,
        "prerendered": rendered,
        "hasTrimmedMedia": out.has_trimmed_media,
        "warnings": warnings,
    });
    Ok((out.bytes, result, staged))
}

/// The formats, for agents and the export dialog.
fn timeline_formats(_: &mut Session, _: &Value) -> Result<Value> {
    Ok(json!(
        TimelineFormat::ALL
            .iter()
            .map(|f| json!({"id": f.id(), "label": f.label(), "extension": f.extension(), "import": true, "export": true}))
            .collect::<Vec<_>>()
    ))
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            "file.importTimeline",
            "Timeline Interchange File...",
            ["File", "Import"],
            None,
            "{path (.xml Final Cut Pro XML from Premiere Pro or .fcpxml .otio .edl .aaf .omf), format?: auto|xml|fcpxml|otio|edl|aaf|omf, edlFrameRate?: number}",
            always,
            import_timeline
        ),
        cmd!(
            "file.exportTimeline",
            "Adobe Premiere Pro Project...",
            ["File", "Export"],
            None,
            "{comp?, path (Final Cut Pro XML .xml for Premiere Pro or .fcpxml .otio .edl .aaf .omf), format?: xml|fcpxml|otio|edl|aaf|omf, prerender?: none|unsupported|all, precomps?: nest|prerender, background?: bool (pre-render and write as a job, jobs.list / jobs.wait; returns {job})}",
            has_comp,
            export_timeline
        ),
        cmd!("file.timelineFormats", "Timeline Interchange Formats", [], None, "{}", always, timeline_formats),
    ]
}
