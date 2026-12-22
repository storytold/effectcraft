//! Settings the desktop frontend applies every frame: dropped files (Import ▸ Default Drag
//! Import As), the memory watch (Memory & CPU ▸ RAM Reserved / Reduce Cache Size When System Is
//! Low on Memory), Startup ▸ Show Home Screen When Opening a Project, and Video ▸ Video Preview
//! output (a second window showing the composition frame, Mercury Transmit-style).

use egui::{Color32, Rect};
use serde_json::Value;
#[cfg(not(target_arch = "wasm32"))]
use serde_json::json;

use crate::EffectcraftApp;
use crate::frames::FrameKey;

/// Settings read once per tick, before any paint (they must keep working while hidden).
pub fn tick(app: &mut EffectcraftApp, ctx: &egui::Context, now: f64) {
    memory_watch(app, ctx, now);
    home_on_open(app, ctx);
}

/// Settings that show or draw something: run in the UI pass, before the panels draw.
pub fn frame(app: &mut EffectcraftApp, ctx: &egui::Context, frame: &eframe::Frame) {
    video_preview(app, ctx, frame);
}

/// Whether this pass opens the Video Preview window. egui closes a window that a pass doesn't
/// show, for whatever reason that pass skipped it (Video Preview off or in the background, the
/// script render screen, the pass that installs fonts after a language change), so the window is
/// open only when the previous pass showed it too: the number of the last pass that did is kept
/// and compared. Call it once, in a pass that shows the window.
fn video_preview_opening(ctx: &egui::Context) -> bool {
    let id = video_preview_shown_pass_id();
    let pass = ctx.cumulative_pass_nr();
    let previous = ctx.data_mut(|d| d.get_temp::<u64>(id));
    ctx.data_mut(|d| d.insert_temp(id, pass));
    previous.is_none_or(|p| p.checked_add(1) != Some(pass))
}

/// Where the number of the last pass that showed the Video Preview window is kept.
fn video_preview_shown_pass_id() -> egui::Id {
    egui::Id::unique("video-preview-shown-pass")
}

/// The position the window was at in the previous pass it was shown (`None` for a window that
/// opens now: its first position isn't a settled move of the old one), and remember `seen`.
fn video_preview_last_position(ctx: &egui::Context, opening: bool, seen: Option<egui::Pos2>) -> Option<egui::Pos2> {
    let id = egui::Id::unique("video-preview-last-position");
    let last = ctx.data_mut(|d| d.remove_temp::<egui::Pos2>(id));
    if let Some(p) = seen {
        ctx.data_mut(|d| d.insert_temp(id, p));
    }
    last.filter(|_| !opening)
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

    if paths.is_empty() && skipped == 0 {
        return;
    }

    let mut errors = Vec::new();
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
        // A dropped Photoshop file asks how to import it (the Import Photoshop File dialog, its
        // Import Kind starting at Default Drag Import As), as File ▸ Import ▸ File… does (#678).
        let layered = rest.iter().any(|p| p.rsplit('.').next().is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "psd" | "psb" | "pcraft")));
        let mut params = json!({
            "paths": rest,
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
        if alt {
            params["sequence"] = json!(false);
        }

        match crate::menus::invoke(app, &ctx, "file.import", params) {
            Ok(result) => {
                import_reported_errors = result["errors"].as_array().is_some_and(|errors| errors.iter().any(Value::is_string));
            }
            Err(e) => errors.push(crate::i18n::tr_args("Cannot import dropped files: {}", &[&e])),
        }
    }

    if !errors.is_empty() {
        let local = errors.join("; ");
        app.ui.status = if import_reported_errors { format!("{}; {local}", app.ui.status) } else { local };
    }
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
fn video_preview(app: &mut EffectcraftApp, ctx: &egui::Context, frame: &eframe::Frame) {
    let focused = ctx.input(|i| i.focused);
    let tex_id = egui::Id::unique("video-preview-tex");
    if !video_preview_active(app, focused) {
        // Not shown this frame, so egui closes the window; showing it again opens a new one.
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

    let opening = video_preview_opening(ctx);
    let monitors = if opening { connected_monitors(ctx, frame) } else { vec![] };
    let builder = preview_builder(&v, title, opening, &monitors);

    let mut closed = false;
    let mut seen = None;
    ctx.show_viewport_immediate(egui::ViewportId::from_hash_of("effectcraft-video-preview"), builder, |vctx, class| {
        // An embedded viewport (no second window on this platform) has the main window's rect.
        if class != egui::ViewportClass::EmbeddedWindow {
            seen = vctx.input(|i| i.viewport().outer_rect.map(|r| r.min));
        }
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

    let last = video_preview_last_position(ctx, opening, seen);
    if let Some(p) = settled_move(&v, seen, last) {
        let pos = Value::Array(vec![Value::from(p.x), Value::from(p.y)]);
        if let Err(e) = app.set_app_pref("video.windowPosition", pos) {
            app.ui.status = e;
        }
    }

    if closed && let Err(e) = app.set_app_pref("video.enableOutput", Value::Bool(false)) {
        app.ui.status = e;
    }
}

/// The saved Video Preview position (`video.windowPosition`), if it holds one.
fn saved_position(v: &effectcraft_engine::prefs::Video) -> Option<egui::Pos2> {
    match v.window_position[..] {
        [x, y] if x.is_finite() && y.is_finite() => Some(egui::pos2(x, y)),
        _ => None,
    }
}

/// The connected monitors, in the points a window's position is in. Empty where the system
/// doesn't list them.
#[cfg(not(target_arch = "wasm32"))]
fn connected_monitors(ctx: &egui::Context, frame: &eframe::Frame) -> Vec<Rect> {
    let Some(window) = frame.winit_window() else { return vec![] };
    let monitors = window.available_monitors();
    monitors
        .map(|m| {
            let (pos, size) = (m.position(), m.size());
            let rect = Rect::from_min_size(egui::pos2(pos.x as f32, pos.y as f32), egui::vec2(size.width as f32, size.height as f32));
            // macOS arranges monitors in points. Elsewhere they are arranged in pixels, and a new
            // window's position is scaled by the monitor it is created on: as a rule the main window's.
            let scale = if cfg!(target_os = "macos") { m.scale_factor() } else { window.scale_factor() };
            rect / (scale as f32 * ctx.zoom_factor())
        })
        .collect()
}

#[cfg(target_arch = "wasm32")]
fn connected_monitors(_: &egui::Context, _: &eframe::Frame) -> Vec<Rect> {
    vec![]
}

/// The Video Preview window's size when it opens, in points.
const PREVIEW_SIZE: egui::Vec2 = egui::vec2(960.0, 540.0);

/// Whether a Video Preview window at `pos` can be seen and dragged: a piece of its title bar is on
/// one of `monitors`. With no monitors to check against, it is taken to be.
fn within_reach(pos: egui::Pos2, monitors: &[Rect]) -> bool {
    let title_bar = Rect::from_min_size(pos, egui::vec2(PREVIEW_SIZE.x, 24.0));
    let shown = |m: &Rect| m.intersect(title_bar).size();
    monitors.is_empty() || monitors.iter().any(|m| shown(m).x >= 48.0 && shown(m).y >= 12.0)
}

/// The Video Preview window. It opens where it last was, so full screen comes back on that
/// monitor (#3839), unless that monitor is gone. The position goes only into the frame that opens
/// it: on later frames a changed position would move the window to where it already is.
fn preview_builder(v: &effectcraft_engine::prefs::Video, title: String, opening: bool, monitors: &[Rect]) -> egui::ViewportBuilder {
    let mut builder = egui::ViewportBuilder::default().with_title(title).with_inner_size(PREVIEW_SIZE);
    if opening && let Some(p) = saved_position(v).filter(|p| within_reach(*p, monitors)) {
        builder = builder.with_position(p);
    }
    if v.device == "fullscreen" {
        builder = builder.with_fullscreen(true);
    }
    builder
}

/// The position to save once the window has moved: where it is now (`seen`) when it was there a
/// frame ago too (`last`, so a drag isn't saved every frame) and that isn't the saved one.
fn settled_move(v: &effectcraft_engine::prefs::Video, seen: Option<egui::Pos2>, last: Option<egui::Pos2>) -> Option<egui::Pos2> {
    let p = seen.filter(|p| p.is_finite() && Some(*p) == last)?;
    saved_position(v).is_none_or(|s| s.distance(p) >= 0.5).then_some(p)
}

#[cfg(test)]
mod video_position_tests {
    use super::*;

    /// #3839: the Video Preview window remembers the monitor it was moved to. A settled move is
    /// saved, survives a settings reload, and the next launch opens the window there.
    #[test]
    fn video_preview_reopens_where_it_was_moved() {
        let mut app = EffectcraftApp::new(effectcraft_engine::Session::default());
        app.session.prefs.video.device = "fullscreen".into();
        let fresh = preview_builder(&app.session.prefs.video, String::new(), true, &[]);
        assert_eq!(fresh.position, None);

        // On a monitor left of the main one.
        let moved = egui::pos2(-1920.0, 40.0);
        assert_eq!(settled_move(&app.session.prefs.video, Some(moved), None), None, "a drag in progress isn't saved");
        let p = settled_move(&app.session.prefs.video, Some(moved), Some(moved)).expect("a settled move is saved");
        app.set_pref("video.windowPosition", Value::Array(vec![Value::from(p.x), Value::from(p.y)])).unwrap();
        assert_eq!(settled_move(&app.session.prefs.video, Some(moved), Some(moved)), None, "an unchanged position isn't saved again");

        let relaunched = effectcraft_engine::prefs::Prefs::from_json(&app.session.prefs.to_json());
        let builder = preview_builder(&relaunched.video, String::new(), true, &[]);
        assert_eq!(builder.position, Some(moved));
        assert_eq!(builder.fullscreen, Some(true));
        // Once open, the window isn't sent back there.
        assert_eq!(preview_builder(&relaunched.video, String::new(), false, &[]).position, None);
    }

    /// #5331: opened where no monitor shows it, the window could be neither seen nor moved back.
    #[test]
    fn the_preview_opens_at_the_saved_position_only_if_its_title_bar_shows() {
        let laptop = Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1512.0, 982.0));
        let left = Rect::from_min_size(egui::pos2(-1920.0, 0.0), egui::vec2(1920.0, 1080.0));
        let opens_there = |x: f32, y: f32, monitors: &[Rect]| {
            let v = effectcraft_engine::prefs::Video { window_position: vec![x, y], ..Default::default() };
            preview_builder(&v, String::new(), true, monitors).position == Some(egui::pos2(x, y))
        };
        assert!(opens_there(-1920.0, 40.0, &[laptop, left]));
        assert!(!opens_there(-1920.0, 40.0, &[laptop]), "the monitor on the left is gone");
        assert!(opens_there(-700.0, 40.0, &[laptop]), "a window partly past the edge can be dragged back");
        assert!(!opens_there(-950.0, 40.0, &[laptop]), "ten points of it are too few to find");
        assert!(!opens_there(100.0, -300.0, &[laptop]), "its lower half shows, but it is dragged by its title bar");
    }

    /// egui closes a window a pass doesn't show: the window opens in the first pass that shows it
    /// after any pass that didn't, and the old window's position isn't carried over.
    #[test]
    fn the_preview_opens_after_every_pass_that_skipped_it() {
        let ctx = egui::Context::default();
        let run = |show: bool, seen: Option<egui::Pos2>| {
            let mut result = None;
            let mut out = ctx.run_ui(egui::RawInput::default(), |_| {
                if show {
                    let opening = video_preview_opening(&ctx);
                    result = Some((opening, video_preview_last_position(&ctx, opening, seen)));
                }
            });
            out.textures_delta.clear();
            result
        };
        let (a, b) = (egui::pos2(-1920.0, 40.0), egui::pos2(10.0, 10.0));
        assert_eq!(run(true, Some(a)), Some((true, None)), "the first pass opens it");
        assert_eq!(run(true, Some(a)), Some((false, Some(a))), "the next one finds it open");
        assert_eq!(run(false, None), None, "a pass that skips it (a font install, a render screen)");
        assert_eq!(run(true, Some(b)), Some((true, None)), "closed by egui: opens again, the old position is dropped");
        assert_eq!(run(true, Some(b)), Some((false, Some(b))));
    }

    /// A language change reinstalls the fonts in a pass that draws nothing, so egui closes the
    /// Video Preview window: the pass that shows it next opens it again (at its saved position),
    /// and the saved position isn't touched meanwhile.
    #[test]
    fn a_language_change_pass_makes_the_preview_open_again() {
        let ctx = egui::Context::default();
        crate::framework::install_headless(&ctx);
        let frame = eframe::Frame::_new_kittest();
        let mut app = EffectcraftApp::new(effectcraft_engine::Session::default());
        app.ui.start_screen = false;
        app.session.prefs.video.enable_output = true;
        app.session.prefs.video.window_position = vec![-1920.0, 40.0];
        let shown = |ctx: &egui::Context| ctx.data(|d| d.get_temp::<u64>(video_preview_shown_pass_id()));
        let pass = |app: &mut EffectcraftApp| {
            let raw = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 480.0))), ..Default::default() };
            let mut out = ctx.run_ui(raw, |ui| app.draw(ui, &frame));
            out.textures_delta.clear();
        };
        for _ in 0..4 {
            pass(&mut app);
        }
        let before = shown(&ctx).expect("the preview is shown once the fonts are ready");
        pass(&mut app);
        assert!(shown(&ctx) > Some(before), "a steady pass shows it");
        let before = shown(&ctx).unwrap();

        app.session.prefs.general.language = "sv".into();
        let mut last = before;
        let mut skipped = false;
        for _ in 0..3 {
            pass(&mut app);
            let now = shown(&ctx).unwrap();
            // Showing it in two passes in a row keeps it open; a gap means egui closed it.
            skipped |= now > last + 1;
            last = now;
        }
        assert!(skipped, "the font install pass skipped the window, so the next one opens it again");
        assert!(last > before, "and the window is shown again");
        assert_eq!(app.session.prefs.video.window_position, [-1920.0, 40.0]);
    }

    /// A settled position is saved while Settings is open without writing the dialog's
    /// unconfirmed edits, and Cancel keeps the new position but drops the edits.
    #[test]
    fn saving_the_position_in_settings_leaves_the_cancelled_edits_out_of_the_saved_file() {
        use effectcraft_engine::config::{ConfigStore, MemoryConfig};
        use effectcraft_engine::prefs::{PREFS_FILE, Prefs};

        let store = std::sync::Arc::new(MemoryConfig::default());
        let mut app = EffectcraftApp::new(effectcraft_engine::Session { config: Some(store.clone()), ..Default::default() });
        app.session.save_prefs();
        let saved = || Prefs::from_json(&store.read(PREFS_FILE).unwrap());
        assert!(!saved().video.enable_output);

        // Settings ▸ Video: Enable Video Preview Output ticked, applied live, not yet confirmed.
        crate::panels::settings::open(&mut app, "Video");
        app.session.prefs.video.enable_output = true;

        let moved = egui::pos2(-1920.0, 40.0);
        app.set_app_pref("video.windowPosition", Value::Array(vec![Value::from(moved.x), Value::from(moved.y)])).unwrap();
        assert!(app.session.prefs.video.enable_output, "the dialog's edit stays live");
        assert_eq!(saved_position(&app.session.prefs.video), Some(moved));
        assert!(!saved().video.enable_output, "the unconfirmed edit isn't written");
        assert_eq!(saved_position(&saved().video), Some(moved));

        // Cancel: the copy from when the dialog opened, with the new position.
        app.session.prefs = app.dialog_state.prefs_snapshot.take().expect("Settings holds its copy");
        assert!(!app.session.prefs.video.enable_output);
        assert_eq!(saved_position(&app.session.prefs.video), Some(moved));
        assert!(!saved().video.enable_output);

        // Outside the dialog it is an ordinary setting change.
        app.set_app_pref("video.enableOutput", Value::Bool(true)).unwrap();
        assert!(saved().video.enable_output);
    }

    /// A setting another writer (a control client, a script) saves while Settings is open stays
    /// saved when the preview saves its position: the dialog's older copy isn't written back.
    #[test]
    fn saving_the_position_in_settings_keeps_what_another_writer_saved_since() {
        use effectcraft_engine::config::{ConfigStore, MemoryConfig};
        use effectcraft_engine::prefs::{PREFS_FILE, Prefs};

        let store = std::sync::Arc::new(MemoryConfig::default());
        let mut app = EffectcraftApp::new(effectcraft_engine::Session { config: Some(store.clone()), ..Default::default() });
        app.session.save_prefs();
        let saved = || Prefs::from_json(&store.read(PREFS_FILE).unwrap());
        let before = saved().general.recent_items;
        let later = before + 3;

        crate::panels::settings::open(&mut app, "Video");
        // Saved by someone else after the dialog took its copy.
        let mut other = saved();
        other.set("general.recentItems", Value::from(later)).unwrap();
        store.write(PREFS_FILE, &other.to_json()).unwrap();

        app.set_app_pref("video.windowPosition", Value::Array(vec![Value::from(-1920.0), Value::from(40.0)])).unwrap();
        assert_eq!(saved().general.recent_items, later, "the other writer's setting isn't rolled back");
        assert_eq!(saved().video.window_position, [-1920.0, 40.0]);
    }
}
