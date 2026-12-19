//! Several Composition viewers (View ▸ New Viewer), as in After Effects. Viewer 0 is the
//! Composition panel, the others are `PanelKind::Viewer(n)` panels. One viewer is *active*: it
//! is the full interactive viewer and shows the active comp. The others show their own comp's
//! frame at that comp's current time; a click (or their tab) makes them active and their comp
//! the active one. New Viewer locks the viewer in use, so it keeps its comp. Opening a comp while
//! the active viewer is locked shows it in an unlocked viewer, or in a new one if every viewer is
//! locked.

use crate::i18n::tr;
use std::sync::Arc;

use effectcraft_engine::project::ItemId;
use egui::{Align2, Color32, Rect, Sense, pos2, vec2};
use serde_json::json;

use crate::EffectcraftApp;
use crate::dock::{PanelKind, WorkspaceExt as _};
use crate::frames::{FrameImage, FrameKey};
use crate::theme::Tokens;

/// A passive viewer's texture: the frame it shows.
pub enum PassiveTexture {
    Cpu(egui::TextureHandle),
    Gpu(egui::TextureId, Arc<effectcraft_gpu::DisplayFrame>),
    /// A half-float frame (32 bpc) through the display pass on egui-wgpu's device.
    Baked(Box<crate::display_gpu::Bake>),
}

impl PassiveTexture {
    /// The texture to draw (`None`: the display pass has not made one).
    fn id(&self) -> Option<egui::TextureId> {
        match self {
            PassiveTexture::Cpu(h) => Some(h.id()),
            PassiveTexture::Gpu(id, _) => Some(*id),
            PassiveTexture::Baked(b) => b.id(),
        }
    }

    /// Where the frame is in the texture (a frame past the texture limit is averaged down).
    fn uv(&self) -> Rect {
        match self {
            PassiveTexture::Baked(b) => b.uv(),
            _ => Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
        }
    }
}

/// The dock panel of viewer `id` (0 = the Composition panel).
pub fn panel(id: u32) -> PanelKind {
    if id == 0 { PanelKind::Composition } else { PanelKind::Viewer(id) }
}

/// The viewer a panel is, if it is one.
pub fn id_of(p: PanelKind) -> Option<u32> {
    match p {
        PanelKind::Composition => Some(0),
        PanelKind::Viewer(n) => Some(n),
        _ => None,
    }
}

/// The active viewer's panel.
pub fn active_panel(app: &EffectcraftApp) -> PanelKind {
    panel(app.ui.active_viewer)
}

pub fn locked(app: &EffectcraftApp, id: u32) -> bool {
    app.ui.locked_tabs.contains(&panel(id).id())
}

/// Viewer `id`'s panel is docked or floating.
fn open(app: &EffectcraftApp, id: u32) -> bool {
    let p = panel(id);
    app.ui.dock.is_open(p)
}

/// The comp viewer `id` shows: the active comp in the active viewer, else its own.
pub fn comp_of(app: &EffectcraftApp, id: u32) -> Option<ItemId> {
    if id == app.ui.active_viewer {
        return app.session.active_comp_id();
    }
    app.ui.viewers.get(&id).copied().flatten().map(ItemId).filter(|c| app.session.project.comp(*c).is_some())
}

/// Draw viewer `id`: the active one is the full viewer; another shows its comp's frame and
/// becomes the active viewer when clicked.
pub fn show(app: &mut EffectcraftApp, ui: &mut egui::Ui, id: u32, rect: Rect) {
    if id == app.ui.active_viewer {
        // A comp opened earlier this frame (the Project panel) is routed next frame by
        // `on_open_comp`, which needs the comp this viewer showed (to keep it when locked).
        if app.session.events.iter().any(|e| matches!(e, effectcraft_engine::Event::OpenComp(_))) {
            ui.ctx().request_repaint();
        } else {
            let c = app.session.active_comp_id().map(|c| c.0);
            app.ui.viewers.insert(id, c);
        }
        super::viewer::show(app, ui, rect);
        return;
    }
    let t = app.tokens;
    let ctx = ui.ctx().clone();
    let p = ui.painter().with_clip_rect(rect);
    p.rect_filled(rect, 0.0, t.pasteboard);
    let resp = ui.interact(rect, egui::Id::unique(("passive-viewer", id)), Sense::click()).on_hover_text(tr("Click to make this viewer active"));
    app.auto.add(&format!("viewers.{id}"), rect, "Composition viewer (click to make it active)");
    match comp_of(app, id).and_then(|cid| Some((cid, app.session.project.comp(cid)?.clone()))) {
        Some((cid, c)) => {
            let (cw, ch) = ((c.width.max(1) as f64 * c.pixel_aspect.max(0.01)) as f32, c.height.max(1) as f32);
            let fit = ((rect.width() - 24.0) / cw).min((rect.height() - 24.0) / ch).max(0.01);
            let r = Rect::from_center_size(rect.center(), vec2(cw * fit, ch * fit));
            // Render at the size it is drawn (eighths, so resizing reuses frames), at most 100%.
            let scale = ((fit * ctx.pixels_per_point()) as f64 * 8.0).ceil().clamp(1.0, 8.0) / 8.0;
            let frame = c.frame_rate.frame_at(app.session.time_of(cid));
            let key = app.frame_key(cid, frame, scale);
            app.shown_series.push(key);
            // A passive viewer keeps the frame it already shows: asking again every pass would
            // render it again as soon as the cache evicts it, in the background, and slow the
            // active comp's preview (#4185). While the active comp plays, an inactive comp's
            // viewer waits for the play to end (Only Cache Active Composition).
            let dc = effectcraft_engine::viewer::DisplayColor::of(&app.session);
            let dkey = display_hash(&super::viewer_tools::display_key(app, dc.is_some()));
            let same_display = ctx.data(|d| d.get_temp::<u64>(egui::Id::unique(("passive-viewer-display", id)))) == Some(dkey);
            let shown = app.passive_tex.get(&id).is_some_and(|(k, _)| *k == key) && same_display;
            let playing_elsewhere = app.ui.only_cache_active_comp && app.playback.playing && app.session.active_comp_id() != Some(cid);
            if !shown && !playing_elsewhere {
                app.request_frame(cid, frame, scale);
            }
            if let Some((key, img)) = app.frames.get_for_viewer(&key, app.passive_tex.get(&id).map(|(k, _)| k)) {
                set_texture(app, &ctx, id, key, img, dc, dkey);
            }
            if let Some((k, _)) = app.passive_tex.get(&id).filter(|(k, _)| k.comp == cid.0) {
                app.shown_series.push(*k);
            }
            match app.passive_tex.get(&id).filter(|(k, _)| k.comp == cid.0).and_then(|(_, tex)| Some((tex.id()?, tex.uv()))) {
                Some((tex, uv)) => {
                    p.image(tex, r, uv, Color32::WHITE);
                }
                None => {
                    let bg = c.background;
                    p.rect_filled(r, 0.0, Color32::from_rgb((bg[0] * 255.0) as u8, (bg[1] * 255.0) as u8, (bg[2] * 255.0) as u8));
                    ctx.request_repaint_after(std::time::Duration::from_millis(50));
                }
            }
            p.rect_stroke(r, 0.0, egui::Stroke::new(1.0, t.separator), egui::StrokeKind::Outside);
        }
        None => {
            p.text(rect.center(), Align2::CENTER_CENTER, tr("Click to show the active composition here"), Tokens::ui(12.0), t.text_faint);
        }
    }
    if resp.clicked() {
        activate(app, &ctx, id);
    }
}

/// Keep the frame viewer `id` shows in its texture.
pub(crate) fn set_texture(
    app: &mut EffectcraftApp,
    ctx: &egui::Context,
    id: u32,
    key: FrameKey,
    img: FrameImage,
    dc: Option<effectcraft_engine::viewer::DisplayColor>,
    dkey: u64,
) {
    let dc_id = egui::Id::unique(("passive-viewer-display", id));
    let same_display = ctx.data(|d| d.get_temp::<u64>(dc_id)) == Some(dkey);
    if let Some((k, _)) = app.passive_tex.get_mut(&id)
        && *k == key
        && same_display
    {
        // An undo or an edit elsewhere can reuse this content at a newer revision. Keep that
        // revision as the lower bound for subsequent intermediate edit frames.
        k.revision = key.revision;
        return;
    }
    ctx.data_mut(|d| d.insert_temp(dc_id, dkey));
    let smooth = app.session.prefs.viewer_zoom_smooth();
    let opts = super::viewer::zoom_texture_options(smooth);
    let pass = |encoding| passive_pass(encoding, dc.as_ref());
    // (only half-float frames use the GPU pass: the browser makes its pipelines only for them)
    let gpu = if matches!(img, FrameImage::CpuF16(_)) { app.display_gpu() } else { None };
    let img = match img {
        // Frames past the display texture limit take the CPU pass (display conversion first, then
        // the averaging down), which the GPU bake leaves out.
        FrameImage::CpuF16(f)
            if app.window_wgpu.is_some() && gpu.as_ref().is_some_and(|g| !crate::display_gpu::Source::F16(f.clone()).needs_cpu_pass(g.max_side())) =>
        {
            FrameImage::CpuF16(f)
        }
        img => cpu_passive_image(app, img, dc.as_ref()),
    };
    let tex = match (img, app.passive_tex.remove(&id)) {
        (FrameImage::Cpu(img), Some((_, PassiveTexture::Cpu(mut h))))
            if h.size() == crate::frames::fitted_size(img.size, crate::frames::max_texture_side(ctx)) =>
        {
            h.set(crate::frames::fit_texture((*img).clone(), crate::frames::max_texture_side(ctx)), opts);
            PassiveTexture::Cpu(h)
        }
        (FrameImage::Cpu(img), old) => {
            free(app, old.map(|(_, t)| t));
            PassiveTexture::Cpu(crate::frames::load_fitted(ctx, format!("viewer-{id}"), (*img).clone(), opts))
        }
        (FrameImage::CpuF16(f), old) => {
            let Some(gpu) = gpu else { return };
            let mut bake = match old {
                Some((_, PassiveTexture::Baked(b))) => b,
                old => {
                    free(app, old.map(|(_, t)| t));
                    Box::default()
                }
            };
            let Some(rs) = &app.window_wgpu else { return };
            bake.show(rs, &gpu, &crate::display_gpu::Source::F16(f.clone()), &pass(f.encoding), smooth);
            PassiveTexture::Baked(bake)
        }
        (FrameImage::Gpu(f), old) => {
            let Some(rs) = &app.wgpu else { return };
            let view = f.texture.create_view(&Default::default());
            let sampler = || super::viewer::zoom_sampler(smooth);
            let mut ren = rs.renderer.write();
            let tid = match old {
                Some((_, PassiveTexture::Gpu(tid, _))) => {
                    ren.update_egui_texture_from_wgpu_texture_with_sampler_options(&rs.device, &view, sampler(), tid);
                    tid
                }
                _ => ren.register_native_texture_with_sampler_options(&rs.device, &view, sampler()),
            };
            PassiveTexture::Gpu(tid, f)
        }
    };
    app.passive_tex.insert(id, (key, tex));
}

/// A passive viewer's display pass: the monitor conversion the active viewer applies (Use
/// Display Color Management), with no channel or exposure of its own; for half-float frames
/// also the HDR step.
fn passive_pass(
    encoding: effectcraft_engine::viewer::FrameEncoding,
    dc: Option<&effectcraft_engine::viewer::DisplayColor>,
) -> effectcraft_engine::viewer::DisplayPass {
    effectcraft_engine::viewer::DisplayPass::new(effectcraft_engine::viewer::Channel::Rgb, false, 0.0, encoding, dc)
}

/// A frame as a passive viewer shows it without the display pass on the GPU: CPU frames through
/// [`passive_pass`] (GPU frames unchanged).
pub(crate) fn cpu_passive_image(app: &EffectcraftApp, img: FrameImage, dc: Option<&effectcraft_engine::viewer::DisplayColor>) -> FrameImage {
    match img {
        FrameImage::Cpu(img) => {
            let pass = passive_pass(super::viewer_tools::rgba8_encoding(app), dc);
            if pass.is_identity() {
                return FrameImage::Cpu(img);
            }
            let mut px: Vec<[u8; 4]> = img.pixels.iter().map(|c| c.to_array()).collect();
            pass.apply_rgba8(&mut px);
            let pixels = px.into_iter().map(|a| Color32::from_rgba_premultiplied(a[0], a[1], a[2], a[3])).collect();
            FrameImage::Cpu(Arc::new(egui::ColorImage::new(img.size, pixels)))
        }
        FrameImage::CpuF16(f) => FrameImage::Cpu(Arc::new(f.to_color_image(&passive_pass(f.encoding, dc)))),
        img => img,
    }
}

/// A hash of the display conversion's inputs (see `viewer_tools::display_key`).
fn display_hash(key: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    key.hash(&mut h);
    h.finish()
}

/// Give a passive viewer's texture back (GPU textures are registered with the renderer).
fn free(app: &EffectcraftApp, tex: Option<PassiveTexture>) {
    match (tex, &app.wgpu) {
        (Some(PassiveTexture::Gpu(id, _)), Some(rs)) => rs.renderer.write().free_texture(&id),
        (Some(PassiveTexture::Baked(mut b)), _) => b.free(app.window_wgpu.as_ref()),
        _ => {}
    }
}

/// Make viewer `id` the active one: its comp becomes the active comp.
pub fn activate(app: &mut EffectcraftApp, ctx: &egui::Context, id: u32) {
    if id == app.ui.active_viewer || !open(app, id) {
        return;
    }
    let active = app.session.active_comp_id();
    let target = comp_of(app, id);
    app.ui.viewers.insert(app.ui.active_viewer, active.map(|c| c.0));
    app.ui.active_viewer = id;
    match target {
        Some(c) if Some(c) != active => {
            if let Err(e) = crate::menus::invoke(app, ctx, "comp.open", json!({"comp": c.0})) {
                app.ui.status = e;
            }
        }
        _ => {
            app.ui.viewers.insert(id, active.map(|c| c.0));
        }
    }
}

/// A comp was opened (comp.open, a Timeline tab, a precomp double-click): it shows in the active
/// viewer, unless that one is locked to another comp: then in an unlocked viewer, or a new one.
pub fn on_open_comp(app: &mut EffectcraftApp, comp: ItemId) {
    let av = app.ui.active_viewer;
    let shown = app.ui.viewers.get(&av).copied().flatten().filter(|s| app.session.project.comp(ItemId(*s)).is_some());
    if locked(app, av) && shown.is_some_and(|s| s != comp.0) {
        let free = app.ui.viewers.keys().copied().find(|v| *v != av && !locked(app, *v) && open(app, *v));
        app.ui.active_viewer = match free {
            Some(v) => v,
            None => add_viewer(app, av),
        };
    }
    app.ui.viewers.insert(app.ui.active_viewer, Some(comp.0));
    // The comp's viewer and its Timeline tab come to the front (unless locked), reopened if they
    // were closed (as in After Effects).
    for p in [active_panel(app), PanelKind::Timeline] {
        let closed = !app.ui.dock.is_open(p);
        if closed || !app.ui.locked_tabs.contains(&p.id()) {
            app.raise_panel(p);
        }
    }
}

/// View ▸ New Viewer: a new viewer of the active comp next to the one in use, which is locked
/// (so it keeps its comp). Returns the new viewer's id.
pub fn new_viewer(app: &mut EffectcraftApp) -> u32 {
    let prev = app.ui.active_viewer;
    let active = app.session.active_comp_id().map(|c| c.0);
    app.ui.viewers.insert(prev, active);
    app.ui.locked_tabs.insert(panel(prev).id());
    let id = add_viewer(app, prev);
    app.ui.viewers.insert(id, active);
    app.ui.active_viewer = id;
    app.show_panel(panel(id));
    id
}

/// Dock a new viewer panel as a tab next to viewer `near`.
fn add_viewer(app: &mut EffectcraftApp, near: u32) -> u32 {
    let id = app.ui.viewers.keys().copied().max().unwrap_or(0).saturating_add(1).max(1);
    app.ui.viewers.insert(id, None);
    let p = panel(id);
    let anchor = [panel(near), PanelKind::Composition].into_iter().find(|q| app.ui.dock.is_open(*q));
    let _ = app.ui.dock.apply(craft_behavior::dock::Action::open(p, anchor), app.ui.dock_locked, crate::dock::permissions);
    id
}

/// A viewer panel was closed: forget it (the Composition panel keeps its slot), and if it was the
/// active viewer another open one takes over.
pub fn on_close(app: &mut EffectcraftApp, p: PanelKind) {
    let Some(id) = id_of(p) else { return };
    let tex = app.passive_tex.remove(&id).map(|(_, t)| t);
    free(app, tex);
    if id != 0 {
        app.ui.viewers.remove(&id);
        app.ui.locked_tabs.remove(&p.id());
    }
    if app.ui.active_viewer == id {
        let next = std::iter::once(0).chain(app.ui.viewers.keys().copied()).find(|v| *v != id && open(app, *v)).unwrap_or(0);
        app.ui.active_viewer = next;
        // The viewer taking over keeps its comp (which becomes the active comp).
        if let Some(c) = app.ui.viewers.get(&next).copied().flatten().map(ItemId).filter(|c| app.session.project.comp(*c).is_some())
            && app.session.active_comp_id() != Some(c)
        {
            app.session.open_comp(c);
        }
    }
}

/// The tab label of viewer `id` ("Composition Intro").
pub fn title(app: &EffectcraftApp, id: u32) -> Option<String> {
    let c = comp_of(app, id)?;
    Some(format!("{} {}", crate::i18n::command_label("window.panel", "Composition"), app.session.project.item(c)?.name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn comp(s: &mut effectcraft_engine::Session, name: &str, color: &str) -> ItemId {
        let id = ItemId(s.execute("comp.new", json!({"name": name, "width": 64, "height": 36, "duration": 2})).unwrap()["comp"].as_u64().unwrap());
        s.execute("layer.newSolid", json!({"name": "Color", "color": color, "width": 64, "height": 36})).unwrap();
        id
    }

    fn draw(app: &mut EffectcraftApp, ctx: &egui::Context, id: u32) {
        let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(256.0, 256.0))), ..Default::default() };
        let mut output = ctx.run_ui(input, |ui| show(app, ui, id, egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(128.0, 256.0))));
        output.textures_delta.clear();
    }

    /// A passive viewer keeps the frame it shows: it is not rendered again every pass once the
    /// cache drops it, and it waits while the active comp plays (Only Cache Active Composition,
    /// #4185). Turning the setting off lets it render again during a play.
    #[test]
    fn a_passive_viewer_does_not_render_the_frame_it_already_shows() {
        let mut s = effectcraft_engine::Session::default();
        let a = comp(&mut s, "A", "#ff0000");
        let b = comp(&mut s, "B", "#0000ff");
        s.open_comp(b);
        let mut app = EffectcraftApp::new(s);
        app.ui.viewers.insert(1, Some(a.0));
        let ctx = egui::Context::default();
        for _ in 0..500 {
            draw(&mut app, &ctx, 1);
            if app.passive_tex.contains_key(&1) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let key = app.passive_tex.get(&1).expect("the passive viewer rendered its frame").0;
        // The frame leaves the cache: the viewer still shows it, and does not render it again.
        app.frames.clear();
        // (a request leaves its key in flight until its render ends, so nothing in flight and
        // nothing cached right after a pass means the pass asked for nothing)
        for _ in 0..3 {
            draw(&mut app, &ctx, 1);
            assert!(app.frames.inflight() == 0 && !app.frames.is_cached(&key), "a shown frame is not rendered again in the background");
        }
        // Playing the active comp: a passive viewer on another comp waits.
        app.playback.playing = true;
        let later = key.frame + 5;
        let tick = app.session.project.comp(a).unwrap().frame_rate.tick_of(later);
        app.session.set_time_of(a, tick);
        let later_key = FrameKey { frame: later, ..key };
        for _ in 0..3 {
            draw(&mut app, &ctx, 1);
            assert!(app.frames.inflight() == 0 && !app.frames.is_cached(&later_key), "a passive viewer does not render while another comp plays");
        }
        // Off, it renders again during the play.
        app.set_pref("previews.onlyCacheActiveComp", json!(false)).unwrap();
        app.apply_prefs(&ctx);
        for _ in 0..500 {
            draw(&mut app, &ctx, 1);
            if app.frames.is_cached(&later_key) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(app.frames.is_cached(&later_key), "the setting off lets the passive viewer render again");
    }

    /// #4669: with the app idle, the frames of a comp no viewer shows (an inactive comp tab)
    /// leave RAM after the grace; the active viewer's and a passive viewer's frames stay.
    ///
    /// Run it alone (`cargo test -p effectcraft-ui-egui --lib panels::viewers::tests::stale`, or
    /// with nextest, which CI uses): every `Frames` registers with the process-global memory
    /// accountant, so other tests in the same process can trim this app's cache and make it fail
    /// (or pass) for the wrong reason.
    #[test]
    fn stale_frames_of_a_comp_no_viewer_shows_leave_and_shown_ones_stay() {
        use craft_behavior::DockSide;
        use craft_behavior::dock::{Action, DockPlacement};
        let mut s = effectcraft_engine::Session::default();
        let gone = comp(&mut s, "Gone", "#00ff00");
        let passive = comp(&mut s, "Passive", "#ff0000");
        let active = comp(&mut s, "Active", "#0000ff");
        s.open_comp(gone);
        let mut h = egui_kittest::Harness::builder()
            .with_size(egui::vec2(1200.0, 800.0))
            .with_context_setup(crate::framework::install_headless)
            .build_eframe(|_| EffectcraftApp::new(s));
        let ctx = h.ctx.clone();
        let settle = |h: &mut egui_kittest::Harness<'_, EffectcraftApp>, done: &dyn Fn(&EffectcraftApp) -> bool, what: &str| {
            for _ in 0..400 {
                h.step();
                if done(h.state()) {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            panic!("{what}");
        };
        let shown = |app: &EffectcraftApp, c: ItemId| app.frame_key(c, 0, 1.0);
        settle(&mut h, &|app| app.frames.is_cached(&shown(app, gone)), "the first comp's frame is cached");
        let gone_key = shown(h.state(), gone);
        // `gone` is last shown before this point.
        let left = web_time::Instant::now();
        crate::menus::invoke(h.state_mut(), &ctx, "comp.open", json!({"comp": passive.0})).unwrap();
        settle(&mut h, &|app| app.frames.is_cached(&shown(app, passive)), "the second comp's frame is cached");
        // A new viewer beside the first (which it locks to `passive`) shows `active`.
        let v = new_viewer(h.state_mut());
        h.state_mut().apply_dock(Action::move_beside(panel(v), PanelKind::Composition, DockPlacement::Split(DockSide::End))).unwrap();
        // (the split leaves the Composition panel behind; bring it to the front)
        h.state_mut().show_panel(PanelKind::Composition);
        crate::menus::invoke(h.state_mut(), &ctx, "comp.open", json!({"comp": active.0})).unwrap();
        settle(&mut h, &|app| app.frames.is_cached(&shown(app, active)), "the active viewer shows its comp");
        settle(&mut h, &|app| app.passive_tex.contains_key(&0), "the passive viewer shows its comp");
        let active_key = shown(h.state(), active);
        let passive_key = h.state().passive_tex.get(&0).map(|(k, _)| *k).unwrap();
        // (only while the grace can't have run out yet: a slow runner may already be past it)
        if left.elapsed() + std::time::Duration::from_millis(500) < crate::frames::STALE_GRACE {
            assert!(h.state().frames.is_cached(&gone_key), "nothing has left within the grace");
        }
        // Idle: passes with no input.
        let deadline = web_time::Instant::now() + crate::frames::STALE_GRACE + std::time::Duration::from_secs(2);
        while h.state().frames.is_cached(&gone_key) && web_time::Instant::now() < deadline {
            h.step();
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let frames = &h.state().frames;
        assert!(!frames.is_cached(&gone_key), "the frames of a comp no viewer shows leave RAM");
        assert!(frames.is_cached(&active_key), "the active viewer's frame stays");
        assert!(frames.is_cached(&passive_key), "the passive viewer's frame stays");
    }

    /// #4669: the shown comp's frames at the scale playback uses stay in RAM while paused (and the
    /// paused scale's while playing), so stopping and playing again renders nothing anew. Run it
    /// alone, like the test above.
    #[test]
    fn paused_viewer_keeps_its_comps_frames_at_the_playback_scale() {
        let mut s = effectcraft_engine::Session::default();
        let c = comp(&mut s, "Shown", "#0000ff");
        let mut h = egui_kittest::Harness::builder()
            .with_size(egui::vec2(1200.0, 800.0))
            .with_context_setup(crate::framework::install_headless)
            .build_eframe(|_| EffectcraftApp::new(s));
        let settle = |h: &mut egui_kittest::Harness<'_, EffectcraftApp>, key: FrameKey, what: &str| {
            for _ in 0..400 {
                h.step();
                if h.state().frames.is_cached(&key) {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            panic!("{what}");
        };
        let paused = h.state().frame_key(c, 0, 1.0);
        settle(&mut h, paused, "the paused viewer's frame is cached");
        assert_eq!(h.state().last_viewer_scale, Some(1.0), "the paused viewer draws at full scale");
        // The preview plays at Half: a play cached its frames at that scale, then stopped.
        h.state_mut().playback.res = Some(2);
        h.state_mut().request_frame_urgent(c, 0, 0.5);
        let played = h.state().frame_key(c, 0, 0.5);
        settle(&mut h, played, "the playback-scale frame is cached");
        // Idle, paused, past the grace.
        let deadline = web_time::Instant::now() + crate::frames::STALE_GRACE + std::time::Duration::from_millis(1500);
        while web_time::Instant::now() < deadline {
            h.step();
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let frames = &h.state().frames;
        assert!(frames.is_cached(&played), "the frames playback would show stay while paused");
        assert!(frames.is_cached(&paused), "the paused viewer's frame stays");
    }

    /// #4669: in CPU Performance mode playback renders draft frames, and at Full resolution at
    /// the paused view's scale: that draft series stays in RAM while paused too. Run it alone,
    /// like the tests above.
    #[test]
    fn paused_viewer_keeps_its_comps_draft_playback_frames() {
        let mut s = effectcraft_engine::Session::default();
        let c = comp(&mut s, "Shown", "#0000ff");
        s.execute("view.res.full", json!({})).unwrap();
        let mut h = egui_kittest::Harness::builder()
            .with_size(egui::vec2(1200.0, 800.0))
            .with_context_setup(crate::framework::install_headless)
            .build_eframe(|_| EffectcraftApp::new(s));
        h.state_mut().ui.viewer.cpu_preview = craft_preview_policy::Mode::Performance;
        let settle = |h: &mut egui_kittest::Harness<'_, EffectcraftApp>, key: FrameKey, what: &str| {
            for _ in 0..400 {
                h.step();
                if h.state().frames.is_cached(&key) {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            panic!("{what}");
        };
        let paused = h.state().frame_key(c, 0, 1.0);
        settle(&mut h, paused, "the paused viewer's frame is cached");
        assert_eq!(h.state().last_viewer_scale, Some(1.0), "the paused viewer draws at full scale");
        // A play cached a draft frame at the same scale, then stopped.
        h.state_mut().playback.playing = true;
        h.state_mut().request_frame_urgent(c, 0, 1.0);
        let played = h.state().frame_key(c, 0, 1.0);
        h.state_mut().playback.playing = false;
        assert_ne!(played, paused, "playback renders draft frames in Performance mode");
        settle(&mut h, played, "the draft playback frame is cached");
        // Idle, paused, past the grace.
        let deadline = web_time::Instant::now() + crate::frames::STALE_GRACE + std::time::Duration::from_millis(1500);
        while web_time::Instant::now() < deadline {
            h.step();
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let frames = &h.state().frames;
        assert!(frames.is_cached(&played), "the draft frames playback would show stay while paused");
        assert!(frames.is_cached(&paused), "the paused viewer's frame stays");
    }
}
