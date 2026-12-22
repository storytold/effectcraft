//! Settings the desktop frontend applies every frame: dropped files (Import ▸ Default Drag
//! Import As), the memory watch (Memory & CPU ▸ RAM Reserved / Reduce Cache Size When System Is
//! Low on Memory), Startup ▸ Show Home Screen When Opening a Project, and Video ▸ Video Preview
//! output (a second window showing the composition frame, Mercury Transmit-style).

#[cfg(not(target_arch = "wasm32"))]
use std::{collections::HashSet, path::Path};

use egui::{Color32, Rect};
use serde_json::Value;
#[cfg(not(target_arch = "wasm32"))]
use serde_json::json;

use crate::EffectcraftApp;
use crate::frames::FrameKey;

/// A file a drop brought in, and whether only a folder walk found it (a folder's numbered stills
/// import as sequences; a file dropped itself stays a still).
#[cfg(not(target_arch = "wasm32"))]
struct DroppedFile {
    path: String,
    from_folder: bool,
}

/// What a drop's paths hold, and what its folders could not give, so the drop can say so instead
/// of staying silent.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
struct DroppedPaths {
    files: Vec<DroppedFile>,
    /// Folders walked to the end without an importable file.
    empty: Vec<String>,
    /// Folders that could not be read at all.
    unreadable: Vec<String>,
    /// Folders with places the walk left out, and those places.
    incomplete: Vec<(String, Vec<String>)>,
}

/// The walk of one dropped folder.
#[cfg(not(target_arch = "wasm32"))]
struct FolderWalk<'a> {
    files: &'a mut Vec<DroppedFile>,
    /// The drop's files so far, with every file dropped itself.
    seen: &'a mut HashSet<String>,
    /// Importable files met, also those the drop already had: the folder is not empty then.
    found: usize,
    /// Places left out: unreadable, too deep, or a link to another folder.
    skipped: Vec<String>,
}

#[cfg(not(target_arch = "wasm32"))]
impl FolderWalk<'_> {
    /// A runaway tree (or a deep one) stops here rather than on the stack.
    const MAX_DEPTH: usize = 32;

    fn skip(&mut self, path: &Path) {
        self.skipped.push(path.to_string_lossy().into_owned());
    }

    fn walk(&mut self, dir: &Path, depth: usize) {
        if depth > Self::MAX_DEPTH {
            return self.skip(dir);
        }
        let Ok(listing) = std::fs::read_dir(dir) else { return self.skip(dir) };
        let listing: Vec<_> = listing.collect();
        if listing.iter().any(Result::is_err) {
            self.skip(dir);
        }
        let mut entries: Vec<_> = listing.into_iter().flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            if entry.file_name().to_string_lossy().starts_with('.') {
                continue;
            }
            let path = entry.path();
            let Ok(kind) = entry.file_type() else {
                self.skip(&path);
                continue;
            };
            if kind.is_dir() {
                self.walk(&path, depth + 1);
            } else if kind.is_symlink() && path.is_dir() {
                // Not followed: it can lead back up, or out of the dropped folder.
                self.skip(&path);
            } else {
                self.file(path.to_string_lossy().into_owned());
            }
        }
    }

    fn file(&mut self, path: String) {
        if matches!(effectcraft_engine::media_browser::kind_of(&path), Some(k) if k != "project") {
            self.found += 1;
            if self.seen.insert(path.clone()) {
                self.files.push(DroppedFile { path, from_folder: true });
            }
        }
    }
}

/// A drop's paths, with folders walked recursively into the files an import takes (the same
/// filter a picked folder gets: no hidden entries, no project files), without duplicates. A file
/// dropped itself counts as that also when a dropped folder holds it, whichever comes first.
#[cfg(not(target_arch = "wasm32"))]
fn expand_dropped(paths: Vec<String>) -> DroppedPaths {
    let paths: Vec<(bool, String)> = paths.into_iter().map(|p| (Path::new(&p).is_dir(), p)).collect();
    let mut loose: HashSet<String> = paths.iter().filter(|(folder, _)| !folder).map(|(_, p)| p.clone()).collect();
    let mut seen = loose.clone();
    let mut out = DroppedPaths::default();
    for (folder, path) in paths {
        if !folder {
            if loose.remove(&path) {
                out.files.push(DroppedFile { path, from_folder: false });
            }
            continue;
        }
        let mut walk = FolderWalk { files: &mut out.files, seen: &mut seen, found: 0, skipped: Vec::new() };
        walk.walk(Path::new(&path), 0);
        let FolderWalk { found, skipped, .. } = walk;
        if skipped.first() == Some(&path) && found == 0 {
            out.unreadable.push(path);
        } else if !skipped.is_empty() {
            out.incomplete.push((path, skipped));
        } else if found == 0 {
            out.empty.push(path);
        }
    }
    out
}

/// What a drop's folders could not give, as messages.
#[cfg(not(target_arch = "wasm32"))]
fn folder_errors(dropped: &DroppedPaths) -> Vec<String> {
    let mut errors = Vec::new();
    for folder in &dropped.empty {
        errors.push(crate::i18n::tr_args("No importable files in dropped folder {}", &[&folder.as_str()]));
    }
    for folder in &dropped.unreadable {
        errors.push(crate::i18n::tr_args("Cannot read dropped folder {}", &[&folder.as_str()]));
    }
    for (folder, skipped) in &dropped.incomplete {
        let first = skipped.first().map_or("", String::as_str);
        errors.push(match skipped.len() {
            0 | 1 => crate::i18n::tr_args("Dropped folder {} was not fully scanned; skipped {}", &[&folder.as_str(), &first]),
            n => crate::i18n::tr_args("Dropped folder {} was not fully scanned; skipped {} and {} more", &[&folder.as_str(), &first, &(n - 1)]),
        });
    }
    errors
}

/// The imports a drop of `files` makes, each with whether numbered stills in it form sequences.
/// Only files a folder walk found (`from_folder`) do; with Alt none do, in one import.
#[cfg(not(target_arch = "wasm32"))]
fn import_groups(app: &EffectcraftApp, files: Vec<String>, from_folder: &HashSet<String>, alt: bool) -> Vec<(Vec<String>, bool)> {
    if alt {
        return vec![(files, false)];
    }
    let (mut folder, mut stills): (Vec<String>, Vec<String>) = files.into_iter().partition(|p| from_folder.contains(p));
    // One frame left of a run whose others were dropped themselves: the sequence import of a lone
    // frame brings its whole run from the disk, those included, so it imports as a still.
    let picked: HashSet<&String> = folder.iter().collect();
    let alone: HashSet<String> = effectcraft_engine::sequence::sequences(app.session.services.as_ref(), &folder, false)
        .into_iter()
        .filter(|run| run.iter().any(|f| !picked.contains(f)))
        .flatten()
        .filter(|f| picked.contains(f))
        .collect();
    stills.extend(folder.extract_if(.., |p| alone.contains(p)));
    [(folder, true), (stills, false)].into_iter().filter(|(paths, _)| !paths.is_empty()).collect()
}

/// Run a drop's imports (`file.import` parameters) one after the other. When one opens a dialog,
/// the ones after it wait until it closes ([`resume_dropped_imports`]), as they do behind an
/// earlier drop's: another dialog would replace it. Returns the errors, and whether an import
/// already put errors of its own in the status line.
#[cfg(not(target_arch = "wasm32"))]
fn run_dropped_imports(app: &mut EffectcraftApp, ctx: &egui::Context, imports: Vec<Value>) -> (Vec<String>, bool) {
    let (mut errors, mut reported) = (Vec::new(), false);
    let mut imports = imports.into_iter();
    while app.dialog_state.dropped_imports.is_empty()
        && let Some(params) = imports.next()
    {
        match crate::menus::invoke(app, ctx, "file.import", params) {
            Ok(result) => {
                reported |= result["errors"].as_array().is_some_and(|errors| errors.iter().any(Value::is_string));
                if crate::menus::waits_on_dialog(&result) {
                    break;
                }
            }
            Err(e) => errors.push(crate::i18n::tr_args("Cannot import dropped files: {}", &[&e])),
        }
    }
    app.dialog_state.dropped_imports.extend(imports);
    (errors, reported)
}

/// Show a drop's errors in the status line, after those its imports `reported` there.
#[cfg(not(target_arch = "wasm32"))]
fn show_drop_errors(app: &mut EffectcraftApp, errors: &[String], reported: bool) {
    if !errors.is_empty() {
        let local = errors.join("; ");
        app.ui.status = if reported { format!("{}; {local}", app.ui.status) } else { local };
    }
}

/// Go on with the imports of a drop that waited for a dialog, once none shows (it was answered or
/// cancelled). Run after the dialogs.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn resume_dropped_imports(app: &mut EffectcraftApp, ctx: &egui::Context) {
    if app.dialog_state.dropped_imports.is_empty() || app.dialog.is_some() {
        return;
    }
    ctx.request_repaint();
    // An agent's click closed the dialog: the drop is the person's, so it goes on once the agent's
    // input, and the gate on it, is done.
    if app.session.command_gate.is_some() {
        return;
    }
    let imports = std::mem::take(&mut app.dialog_state.dropped_imports);
    let (errors, reported) = run_dropped_imports(app, ctx, imports);
    show_drop_errors(app, &errors, reported);
}

/// Settings read once per tick, before any paint (they must keep working while hidden).
pub fn tick(app: &mut EffectcraftApp, ctx: &egui::Context, now: f64) {
    memory_watch(app, ctx, now);
    home_on_open(app, ctx);
}

/// Settings that show or draw something: run in the UI pass, before the panels draw.
pub fn frame(app: &mut EffectcraftApp, ctx: &egui::Context) {
    video_preview(app, ctx);
}

/// Import native file drops through the same command as the file picker. Run after the dock
/// layout to use the current viewer rectangle for drops that also add layers.
#[cfg(not(target_arch = "wasm32"))]
pub fn dropped_files(app: &mut EffectcraftApp, ui: &egui::Ui, bounds: Rect) {
    use egui::{Align2, Stroke, StrokeKind, vec2};

    let ctx = ui.ctx().clone();
    let hovered = ctx.input(|i| i.raw.hovered_files.len());
    if hovered != 0 {
        let label =
            if hovered == 1 { crate::i18n::tr("Drop file to import").to_string() } else { crate::i18n::tr_args("Drop {} files to import", &[&hovered]) };
        let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("native-file-drop")));
        painter.rect_stroke(bounds.shrink(8.0), 6.0, Stroke::new(2.0, app.tokens.accent), StrokeKind::Inside);
        let hint = Rect::from_center_size(bounds.center(), vec2(300.0, 46.0));
        painter.rect_filled(hint, 6.0, app.tokens.panel_bg);
        painter.text(hint.center(), Align2::CENTER_CENTER, &label, crate::theme::Tokens::medium(14.0), app.tokens.text);
        app.auto.add("file.dropTarget", hint, &label);
    }

    let (paths, skipped) = ctx.input(|i| {
        let mut paths = Vec::new();
        let mut skipped = 0;
        for file in &i.raw.dropped_files {
            if file.path().is_absolute() {
                paths.push(file.path().to_string_lossy().into_owned());
            } else {
                skipped += 1;
            }
        }
        (paths, skipped)
    });
    let dropped = expand_dropped(paths);
    let mut errors = folder_errors(&dropped);
    if dropped.files.is_empty() && skipped == 0 && errors.is_empty() {
        return;
    }
    let from_folder: HashSet<String> = dropped.files.iter().filter(|f| f.from_folder).map(|f| f.path.clone()).collect();
    let paths: Vec<String> = dropped.files.into_iter().map(|f| f.path).collect();

    let mut import_reported_errors = false;
    if skipped != 0 {
        errors.push(crate::i18n::tr_args("Skipped {} dropped file(s) without a local path. Use File ▸ Import ▸ File…", &[&skipped]));
    }

    // Taken once per drop frame, so a handed-over flag cannot survive into a later, unrelated
    // drop (#2661).
    let handed_by_a_floating_window = std::mem::take(&mut app.forwarded.dropped_on_timeline);

    let (proj, rest): (Vec<String>, Vec<String>) = paths.into_iter().partition(|p| {
        let l = p.to_ascii_lowercase();
        l.ends_with(".ecproj") || l.ends_with(".ecprojx")
    });

    if proj.len() > 1 {
        errors.push(crate::i18n::tr_args("Only one project can be opened per drop; skipped {} more", &[&proj.len().saturating_sub(1)]));
    }
    // While the After Effects losses prompt waits, opening a project would replace it (and the
    // project the answer imports into): the project waits for the answer, dropped again after it.
    let proj = if crate::panels::aep_losses::asking(app) && !proj.is_empty() {
        errors.push(crate::i18n::tr_args("Skipped {} more file(s) while a dialog is open; import them again after it", &[&1]));
        Vec::new()
    } else {
        proj
    };

    // After Effects projects import as projects (File ▸ Import ▸ Adobe After Effects Project…),
    // each into a folder named after its file, opening its first composition.
    let (aep, mut rest): (Vec<String>, Vec<String>) = rest.into_iter().partition(|p| effectcraft_engine::commands::is_aep_path(p));
    // A project in the drop changes the active composition: the other files go to the Project
    // panel only, not into a composition.
    let has_project = !proj.is_empty() || !aep.is_empty();

    // Opened first, so the other files land in the project it opens. While it waits on Save
    // changes? the rest of the drop is skipped with a note: it would land in the project about
    // to be replaced.
    let mut waiting = false;
    if let Some(p) = proj.first() {
        match crate::menus::invoke(app, &ctx, "file.open", json!({"path": p})) {
            Ok(r) => waiting = crate::menus::waits_on_dialog(&r),
            Err(e) => errors.push(crate::i18n::tr_args("Cannot open dropped project {}: {}", &[&p, &e])),
        }
    }
    let mut aep = aep;
    if waiting {
        let skipped = rest.len() + aep.len();
        if skipped > 0 {
            errors.push(crate::i18n::tr_args("Skipped {} more file(s) while a dialog is open; import them again after it", &[&skipped]));
        }
        rest.clear();
        aep.clear();
    }

    // One with losses asks first; the projects after it wait for the answer, the other files
    // import meanwhile. The errors name their files.
    errors.extend(crate::menus::import_aep_projects(app, aep));

    if !rest.is_empty() {
        let viewer = app
            .auto
            .elements
            .iter()
            .find(|e| e.id == "viewer.area")
            .map(|e| Rect::from_min_size(egui::pos2(e.rect[0], e.rect[1]), egui::vec2(e.rect[2], e.rect[3])));

        // Dropping a file on the Timeline adds it to the composition the panel shows, as it does
        // on the viewer (#2588); the import decides the layer's position.
        let over_timeline = handed_by_a_floating_window
            || ctx.input(|i| i.pointer.hover_pos()).is_some_and(|p| {
                app.auto
                    .elements
                    .iter()
                    .find(|e| e.id == "panel.Timeline")
                    .is_some_and(|e| Rect::from_min_size(egui::pos2(e.rect[0], e.rect[1]), egui::vec2(e.rect[2], e.rect[3])).contains(p))
            });

        let at = if !has_project && !over_timeline {
            ctx.input(|i| i.pointer.hover_pos()).filter(|p| viewer.is_some_and(|v| v.contains(*p))).and_then(|p| crate::panels::viewer::screen_to_comp(&ctx, p))
        } else {
            None
        };

        // Dropped files import as stills and folders' numbered stills as sequences; Alt-drag
        // imports a folder's files one by one (After Effects).
        let alt = ctx.input(|i| i.modifiers.alt);
        let mut imports = Vec::new();
        for (paths, sequence) in import_groups(app, rest, &from_folder, alt) {
            // A dropped Photoshop file asks how to import it (the Import Photoshop File dialog, its
            // Import Kind starting at Default Drag Import As), as File ▸ Import ▸ File… does (#678).
            let layered = paths.iter().any(|p| p.rsplit('.').next().is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "psd" | "psb" | "pcraft")));
            let mut params = json!({
                "paths": paths,
                "drag": true,
                "addToComp": !has_project && (at.is_some() || over_timeline),
                "position": at,
                "background": true
            });
            // While the losses prompt of a project dropped with it shows, a Photoshop file imports
            // with Default Drag Import As: one dialog at a time.
            if !layered || crate::panels::aep_losses::asking(app) {
                params["importAs"] = json!(app.session.prefs.drag_import_as());
            }
            if sequence || alt {
                params["sequence"] = json!(sequence);
            }
            imports.push(params);
        }
        let (failed, reported) = run_dropped_imports(app, &ctx, imports);
        errors.extend(failed);
        import_reported_errors = reported;
    }

    show_drop_errors(app, &errors, import_reported_errors);
}

/// Re-read the system's free memory every 30 s (cache budgets follow it; on Windows each
/// reading starts PowerShell in the background, so it isn't done more often).
pub(crate) fn memory_watch(app: &mut EffectcraftApp, ctx: &egui::Context, now: f64) {
    let id = egui::Id::unique("prefs-memory-watch");
    // While free disk space keeps frames and layers out of the disk cache, the idle passes ask
    // for no repaint (nothing to write): keep a frame coming so its free space is read again and
    // the RAM frames are written once there is room (the reading lands between frames).
    if app.session.disk_cache.as_ref().is_some_and(|dc| !dc.accepts_writes()) {
        ctx.request_repaint_after(std::time::Duration::from_secs(5));
    }
    let last = ctx.data(|d| d.get_temp::<f64>(id));
    if last.is_some_and(|t| now - t < 30.0) {
        return;
    }
    ctx.data_mut(|d| d.insert_temp(id, now));
    // The first frame only records the time: tests and short runs don't query the system.
    if last.is_some() {
        app.session.memory_tick();
    }
}

/// Startup ▸ Show Home Screen When Opening a Project.
pub(crate) fn home_on_open(app: &mut EffectcraftApp, ctx: &egui::Context) {
    let id = egui::Id::unique("prefs-last-project");
    let path = app.session.path.clone();
    let last = ctx.data(|d| d.get_temp::<Option<String>>(id));
    ctx.data_mut(|d| d.insert_temp(id, path.clone()));
    let Some(last) = last else { return };
    let opened = app.session.journal.last().is_some_and(|(c, _)| matches!(c.as_str(), "file.open" | "file.openRecent" | "file.revert"));
    if path.is_some() && path != last && opened && app.session.prefs.startup.show_home_on_open_project {
        app.ui.start_screen = true;
    }
}

/// Video ▸ Mirror on Computer Monitor off: during playback the Composition panel leaves the
/// frame to the Video Preview window.
pub fn main_viewer_hidden(app: &EffectcraftApp) -> bool {
    let v = &app.session.prefs.video;
    v.enable_output && !v.mirror_on_monitor && app.playback.playing
}

/// Whether the Video Preview window shows now (Disable Video Output When in Background).
pub fn video_preview_active(app: &EffectcraftApp, focused: bool) -> bool {
    let v = &app.session.prefs.video;
    v.enable_output && (focused || !v.disable_when_background)
}

pub(crate) fn release_native_video(app: &mut EffectcraftApp) {
    if let Some((id, _, _)) = app.video_native.take()
        && let Some(rs) = &app.wgpu
    {
        rs.renderer.write().free_texture(&id);
    }
}

/// Keep a separate binding to the same texture. The viewer can rebind its own ID
/// during playback without changing the last frame sent to the second screen.
fn native_video(app: &mut EffectcraftApp, update: bool) -> Option<(egui::TextureId, [usize; 2])> {
    if update {
        let Some((_, key, frame)) = app.viewer_native.as_ref().filter(|(id, key, _)| app.viewer_shown == Some((Some(*id), *key))) else {
            release_native_video(app);
            return None;
        };
        if app.video_native.is_none_or(|(_, shown, _)| shown != *key) {
            let rs = app.wgpu.as_ref()?;
            let view = frame.texture.create_view(&Default::default());
            let sampler = crate::panels::viewer::zoom_sampler(app.session.prefs.viewer_zoom_smooth());
            let mut renderer = rs.renderer.write();
            let id = match app.video_native {
                Some((id, _, _)) => {
                    renderer.update_egui_texture_from_wgpu_texture_with_sampler_options(&rs.device, &view, sampler, id);
                    id
                }
                None => renderer.register_native_texture_with_sampler_options(&rs.device, &view, sampler),
            };
            app.video_native = Some((id, *key, [frame.width as usize, frame.height as usize]));
        }
    }
    app.video_native.map(|(id, _, size)| (id, size))
}

fn video_update(app: &EffectcraftApp, has_cpu_frame: bool) -> bool {
    !app.playback.playing || app.session.prefs.video.output_during_playback || (app.video_native.is_none() && !has_cpu_frame)
}

#[test]
fn frozen_native_video_holds_the_second_screen_frame_until_updates_resume() {
    let mut app = EffectcraftApp::new(effectcraft_engine::Session::default());
    let last = FrameKey { revision: 1, content: 3, comp: 1, frame: 12, scale: 1000, view: 0, opts: 0 };
    let held = egui::TextureId::User(3);
    app.video_native = Some((held, last, [640, 360]));
    app.viewer_shown = Some((Some(egui::TextureId::User(4)), FrameKey { frame: 13, ..last }));
    app.playback.playing = true;
    app.session.prefs.video.output_during_playback = false;
    assert!(!video_update(&app, false));
    assert_eq!(native_video(&mut app, false), Some((held, [640, 360])));
    // Resuming on a CPU frame releases the frozen GPU binding.
    assert!(native_video(&mut app, true).is_none());
    assert!(app.video_native.is_none());
    // Frozen output needs one frame when re-enabled, then holds either kind.
    assert!(video_update(&app, false));
    assert!(!video_update(&app, true));
}

/// Video ▸ Enable Video Preview Output: a second native window with the current composition
/// frame, letterboxed on black. Video Device "Full Screen" opens it full screen (move it to the
/// external display first); Video Output During Playback off holds the last frame while playing.
fn video_preview(app: &mut EffectcraftApp, ctx: &egui::Context) {
    let focused = ctx.input(|i| i.focused);
    let tex_id = egui::Id::unique("video-preview-tex");
    if !video_preview_active(app, focused) {
        if !app.session.prefs.video.enable_output {
            release_native_video(app);
            ctx.data_mut(|d| d.remove::<(FrameKey, egui::TextureHandle)>(tex_id));
        }
        return;
    }
    let v = app.session.prefs.video.clone();
    let key = app.viewer_shown.as_ref().map(|(_, k)| *k);
    let cur: Option<(FrameKey, egui::TextureHandle)> = ctx.data(|d| d.get_temp(tex_id));
    let update = video_update(app, cur.is_some());
    let native = native_video(app, update);
    let tex = match (update, key, cur) {
        _ if native.is_some() => None,
        (true, Some(k), Some((ck, t))) if ck == k => Some(t),
        (true, Some(k), prev) => match app.viewer_pixels() {
            Some(img) => {
                let opts = crate::panels::viewer::zoom_texture_options(app.session.prefs.viewer_zoom_smooth());
                let t = match prev {
                    Some((_, mut t)) => {
                        t.set(crate::frames::fit_texture((*img).clone(), crate::frames::max_texture_side(ctx)), opts);
                        t
                    }
                    None => crate::frames::load_fitted(ctx, "video-preview", (*img).clone(), opts),
                };
                ctx.data_mut(|d| d.insert_temp(tex_id, (k, t.clone())));
                Some(t)
            }
            None => prev.map(|p| p.1),
        },
        (_, _, prev) => prev.map(|p| p.1),
    };

    let title =
        format!("Video Preview — {}", app.session.active_comp_id().and_then(|c| app.session.project.item(c)).map(|i| i.name.clone()).unwrap_or_default());

    let mut builder = egui::ViewportBuilder::default().with_title(title).with_inner_size([960.0, 540.0]);

    if v.device == "fullscreen" {
        builder = builder.with_fullscreen(true);
    }

    let mut closed = false;
    ctx.show_viewport_immediate(egui::ViewportId::from_hash_of("effectcraft-video-preview"), builder, |vctx, _| {
        egui::CentralPanel::default().frame(egui::Frame::NONE.fill(Color32::BLACK)).show(vctx, |ui| {
            let area = ui.max_rect();
            if let Some((id, size)) = native.or_else(|| tex.as_ref().map(|t| (t.id(), t.size()))) {
                let [w, h] = size.map(|x| x.max(1) as f32);
                let s = (area.width() / w).min(area.height() / h);
                let r = Rect::from_center_size(area.center(), egui::vec2(w * s, h * s));
                ui.painter().image(id, r, Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), Color32::WHITE);
            }
        });
        if vctx.input(|i| i.viewport().close_requested()) {
            closed = true;
        }
    });

    if closed && let Err(e) = app.set_pref("video.enableOutput", Value::Bool(false)) {
        app.ui.status = e;
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use serde_json::json;

    use super::{DroppedPaths, FolderWalk, expand_dropped, resume_dropped_imports};

    /// A fresh folder for one test (cleared first, so a killed run leaves nothing behind).
    fn base(name: &str) -> std::io::Result<std::path::PathBuf> {
        let dir = std::env::temp_dir().join(format!("ec-3354-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)?;
        Ok(dir)
    }

    fn name(path: &str) -> String {
        std::path::Path::new(path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    }

    #[test]
    fn a_dropped_folder_is_walked_recursively_and_filtered() -> std::io::Result<()> {
        let dir = base("walk")?;
        std::fs::create_dir_all(dir.join("sub/deeper"))?;
        for p in ["a.png", "sub/b.png", "sub/deeper/c.png"] {
            std::fs::write(dir.join(p), b"x")?;
        }
        for p in ["notes.txt", "project.ecproj", ".hidden.png"] {
            std::fs::write(dir.join(p), b"x")?;
        }
        let DroppedPaths { files, empty, unreadable, incomplete } = expand_dropped(vec![dir.to_string_lossy().into_owned()]);
        let names: Vec<String> = files.iter().map(|f| name(&f.path)).collect();
        assert_eq!(names, ["a.png", "b.png", "c.png"], "{names:?}");
        assert!(files.iter().all(|f| f.from_folder), "a folder's files keep their origin");
        assert!(empty.is_empty());
        assert!(unreadable.is_empty() && incomplete.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn a_folder_with_nothing_importable_is_reported() -> std::io::Result<()> {
        let dir = base("empty")?;
        std::fs::write(dir.join("readme.txt"), b"x")?;
        let path = dir.to_string_lossy().into_owned();
        let DroppedPaths { files, empty, unreadable, incomplete } = expand_dropped(vec![path.clone()]);
        assert!(files.is_empty());
        assert_eq!(empty, [path]);
        assert!(unreadable.is_empty() && incomplete.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn a_file_dropped_beside_its_folder_is_imported_once() -> std::io::Result<()> {
        let dir = base("dedupe")?;
        let file = dir.join("a.png");
        std::fs::write(&file, b"x")?;
        let folder = dir.to_string_lossy().into_owned();
        let file = file.to_string_lossy().into_owned();
        let DroppedPaths { files, empty, .. } = expand_dropped(vec![folder, file.clone()]);
        assert_eq!(files.iter().map(|f| f.path.clone()).collect::<Vec<_>>(), [file]);
        assert!(empty.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    /// A folder dropped after one of its files is not empty: the file is a duplicate, not a miss.
    #[test]
    fn a_folder_dropped_after_one_of_its_files_is_not_empty() -> std::io::Result<()> {
        let dir = base("reverse")?;
        let file = dir.join("a.png");
        std::fs::write(&file, b"x")?;
        let folder = dir.to_string_lossy().into_owned();
        let file = file.to_string_lossy().into_owned();
        let DroppedPaths { files, empty, .. } = expand_dropped(vec![file.clone(), folder]);
        assert_eq!(files.iter().map(|f| f.path.clone()).collect::<Vec<_>>(), [file]);
        assert!(empty.is_empty(), "the folder holds an importable file");
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    /// Files past the depth cap are not silently missing: the folder is reported as partly scanned,
    /// not as empty, with or without files above the cap.
    #[test]
    fn a_folder_deeper_than_the_walk_is_reported_incomplete() -> std::io::Result<()> {
        let dir = base("deep")?;
        let deep = (0..=FolderWalk::MAX_DEPTH).fold(dir.clone(), |d, _| d.join("d"));
        std::fs::create_dir_all(&deep)?;
        std::fs::write(deep.join("bottom.png"), b"x")?;
        let folder = dir.to_string_lossy().into_owned();
        for found in [0, 1] {
            if found == 1 {
                std::fs::write(dir.join("top.png"), b"x")?;
            }
            let DroppedPaths { files, empty, unreadable, incomplete } = expand_dropped(vec![folder.clone()]);
            assert_eq!(files.len(), found);
            assert!(empty.is_empty() && unreadable.is_empty());
            assert_eq!(incomplete, [(folder.clone(), vec![deep.to_string_lossy().into_owned()])]);
        }
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    /// An agent's click can close the dialog the rest of a person's drop waits for: the rest waits for
    /// the end of the agent's input too, instead of running behind (and being refused by) its gate.
    #[test]
    fn a_waiting_drop_goes_on_after_an_agents_input_not_behind_its_gate() {
        let mut app = crate::EffectcraftApp::new(effectcraft_engine::Session::default());
        let ctx = egui::Context::default();
        app.dialog_state.dropped_imports = vec![json!({"paths": ["/drop/Layers.psd"], "drag": true})];
        app.session.command_gate =
            Some(std::sync::Arc::new(|_: &mut effectcraft_engine::Session, _: &str, _: &serde_json::Value| Err("outside the agent's folders".into())));
        resume_dropped_imports(&mut app, &ctx);
        assert_eq!((app.dialog, app.dialog_state.dropped_imports.len()), (None, 1), "still waiting");
        app.session.command_gate = None;
        resume_dropped_imports(&mut app, &ctx);
        assert_eq!((app.dialog, app.dialog_state.dropped_imports.len()), (Some(crate::Dialog::Form), 0), "the Photoshop file asks");
    }
}
