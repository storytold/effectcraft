//! The Footage panel (double-click footage in the Project panel): the source on its own time
//! ruler, play / pause, In and Out marks, and the Edit Target buttons — Overlay Edit and Ripple
//! Insert Edit — that cut the marked range into the active composition at its current time.
//! Time, marks and edits run `footage.*` commands (state in `EditorState::footage_panel`);
//! the Play/Pause flag is local egui state.

use crate::i18n::{tr, tr_args};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use effectcraft_engine::commands::footage_panel;
use effectcraft_engine::project::{FootageKind, ItemKind};
use effectcraft_engine::render::CancellableFootage;
use effectcraft_engine::time::{FrameRate, Tick};
use egui::{Align2, Color32, Rect, Sense, Stroke, pos2, vec2};
use serde_json::json;

use super::panel_kit as kit;
use crate::EffectcraftApp;
use crate::theme::Tokens;

/// What a picture of the panel is of: (item, time, session revision, footage reloads, read size
/// in pixels). Reloads leave the revision as it is, so they are counted apart, as thumbnails do.
type FrameKey = (u64, i64, u64, u64, [u32; 2]);
/// The last read that finished and its frame (`None`: that read gave none).
type Shown = (FrameKey, Option<(egui::TextureHandle, [u32; 2])>);
/// A read in flight: its key, its cancel flag, and the slot its frame lands in.
type Pending = (FrameKey, Arc<AtomicBool>, Arc<Mutex<Option<Option<egui::ColorImage>>>>);
/// Playback's read-ahead: the last frame asked for, and the frames read but not yet due, oldest first.
type Ahead = (FrameKey, Vec<Shown>);
/// Frames playback may read ahead of its clock.
const AHEAD: i64 = 4;

/// Drops playback's frames read ahead and calls off the read in flight with them.
fn drop_read_ahead(ctx: &egui::Context) {
    ctx.data_mut(|d| {
        if d.remove_temp::<Ahead>(egui::Id::unique("footage-panel-ahead")).is_some()
            && let Some((_, cancel, _)) = d.get_temp::<Pending>(egui::Id::unique("footage-panel-read"))
        {
            cancel.store(true, Ordering::SeqCst);
        }
    });
}

/// Playback's read-ahead at frame `key` (clock frame `now`); pause, another item, a reload, a new
/// size or a jump back (the loop to the start, also of footage shorter than the read-ahead) drops it.
fn read_ahead(ctx: &egui::Context, playing: bool, key: FrameKey, now: i64, fr: FrameRate) -> Option<Ahead> {
    // The clock frame last time: a clock gone back (a loop wrap) drops what was read ahead of it.
    let cid = egui::Id::unique("footage-panel-ahead-clock");
    let before: Option<i64> = ctx.data_mut(|d| {
        let before = d.get_temp(cid);
        d.insert_temp(cid, now);
        before
    });
    let ahead: Ahead = ctx.data(|d| d.get_temp(egui::Id::unique("footage-panel-ahead")))?;
    let last = ahead.0;
    let forward = before.is_none_or(|b| now >= b) && fr.frame_at(Tick(last.1)) <= now.saturating_add(AHEAD);
    if playing && (last.0, last.2, last.3, last.4) == (key.0, key.2, key.3, key.4) && forward {
        return Some(ahead);
    }
    drop_read_ahead(ctx);
    None
}

/// The frame playback reads next, at clock frame `now`: the one after `last` (the last asked for;
/// `None`: none yet, and `now` is up if `now_shown`), or `now` once that is more than AHEAD behind;
/// none more than AHEAD ahead or past the end.
fn next_read(fr: FrameRate, last: Option<i64>, now: i64, now_shown: bool, dur: Tick) -> Option<Tick> {
    let next = last.map_or(if now_shown { now.saturating_add(1) } else { now }, |l| l.saturating_add(1));
    let next = if next.saturating_add(AHEAD) < now { now } else { next };
    let at = fr.tick_of(next);
    (next <= now.saturating_add(AHEAD) && at < dur).then_some(at)
}

/// Forgets what the panel read for a project replaced since (its `project_closed` flag swapped):
/// none of its frames shows, and its read in flight, called off, no longer holds up the next read,
/// also when its decode doesn't stop when called off. `[shown, pending, ahead]` are the panel's ids.
fn forget_closed_project(ctx: &egui::Context, flag: &Arc<AtomicBool>, [sid, pid, aid]: [egui::Id; 3]) {
    let fid = egui::Id::unique("footage-panel-project");
    if ctx.data(|d| d.get_temp::<Arc<AtomicBool>>(fid)).is_some_and(|f| Arc::ptr_eq(&f, flag)) {
        return;
    }
    ctx.data_mut(|d| {
        if let Some((_, cancel, _)) = d.remove_temp::<Pending>(pid) {
            cancel.store(true, Ordering::SeqCst);
        }
        d.remove::<Shown>(sid);
        d.remove::<Ahead>(aid);
        d.insert_temp(fid, Arc::clone(flag));
    });
}

/// Takes the latest of `frames` read ahead that the clock (at tick `t`) has got to, dropping older ones.
fn take_due(frames: &mut Vec<Shown>, t: i64) -> Option<Shown> {
    let i = frames.iter().rposition(|(k, _)| k.1 <= t)?;
    frames.drain(..=i).next_back()
}

/// The Footage panel for the item opened into it: the frame at the panel's current time (read off
/// the UI thread at its drawn size, kept per item, time and session revision), a ruler with the
/// in/out span and CTI that scrubs on click or drag, Play/Pause, set In/Out, and Ripple Insert /
/// Overlay Edit into the active comp. A solid shows its colour, footage without video says so, and
/// an empty panel explains how to open one. Time changes run `footage.*` commands; the panel's
/// Play/Pause flag is local egui state.
pub fn show(app: &mut EffectcraftApp, ui: &mut egui::Ui, rect: Rect) {
    let t = app.tokens;
    let ctx = ui.ctx().clone();
    let p = ui.painter().with_clip_rect(rect);
    p.rect_filled(rect, 0.0, t.pasteboard);
    let Some(view) = app.session.state.footage_panel.clone() else {
        // Wrapped to the panel, so a narrow panel breaks the hint into lines instead of clipping it.
        let hint = tr("Double-click footage in the Project panel to open it here");
        let mut job = egui::text::LayoutJob::simple(hint.to_owned(), Tokens::ui(12.0), t.text_faint, (rect.width() - 20.0).max(40.0));
        job.halign = egui::Align::Center;
        let galley = p.layout_job(job);
        p.galley(pos2(rect.center().x, rect.center().y - galley.size().y * 0.5), galley, t.text_faint);
        app.auto.add("footage.empty", rect, "Footage panel (empty)");
        return;
    };
    let Some(item) = app.session.project.item(view.item).cloned() else {
        app.session.state.footage_panel = None;
        return;
    };
    let footage = match &item.kind {
        ItemKind::Footage(f) => Some(f.clone()),
        _ => None,
    };
    let (dur, fr) = match &footage {
        Some(f) if f.kind != FootageKind::Still && f.duration > Tick::ZERO => (f.duration, f.frame_rate),
        Some(f) => (Tick::from_seconds_f64(10.0), f.frame_rate),
        None => (Tick::from_seconds_f64(10.0), FrameRate::FPS_30),
    };
    // Title strip.
    let top = Rect::from_min_size(rect.min, vec2(rect.width(), 24.0));
    p.rect_filled(top, 0.0, t.panel_bg);
    p.text(pos2(top.min.x + 10.0, top.center().y), Align2::LEFT_CENTER, tr_args("Footage: {}", &[&item.name]), Tokens::semibold(12.0), t.text);
    app.auto.add("footage.title", top, &item.name);
    // Bottom: ruler and controls.
    // Rows, bottom up: Edit Target buttons, transport, ruler.
    let edit_row = Rect::from_min_max(pos2(rect.min.x, rect.max.y - 30.0), rect.max);
    let bar = Rect::from_min_max(pos2(rect.min.x, edit_row.min.y - 28.0), pos2(rect.max.x, edit_row.min.y));
    let ruler = Rect::from_min_max(pos2(rect.min.x + 10.0, bar.min.y - 26.0), pos2(rect.max.x - 10.0, bar.min.y - 4.0));
    p.rect_filled(Rect::from_min_max(pos2(rect.min.x, ruler.min.y - 4.0), rect.max), 0.0, t.panel_bg);
    // Canvas.
    let area = Rect::from_min_max(pos2(rect.min.x, top.max.y), pos2(rect.max.x, ruler.min.y - 4.0));
    let play_id = egui::Id::unique("footage-playing");
    let playing: bool = ctx.data(|d| d.get_temp(play_id).unwrap_or(false));
    if let Some(f) = &footage
        && f.has_video
    {
        // Frames are read off the UI thread (inline on wasm32, which has no threads) at the size
        // they are drawn, the footage's own at most; until the next lands the last stays up.
        let fit = ((area.width() - 20.0) / f.width as f32).min((area.height() - 20.0) / f.height as f32).max(0.01) * ctx.pixels_per_point();
        let size = (f.width > 0 && f.height > 0)
            .then(|| [(f.width as f32 * fit).min(f.width as f32).max(1.0) as u32, (f.height as f32 * fit).min(f.height as f32).max(1.0) as u32])
            // At the footage's own size, an unsized read shares the frame the viewer caches.
            .filter(|&[w, h]| (w, h) != (f.width, f.height));
        let reloads = app.session.footage_reloads.load(Ordering::Relaxed);
        let revision = app.session.revision;
        let key_at = |at: Tick| (view.item.0, at.0, revision, reloads, size.unwrap_or_default());
        let key = key_at(view.time);
        let (sid, pid, aid) = (egui::Id::unique("footage-panel-tex"), egui::Id::unique("footage-panel-read"), egui::Id::unique("footage-panel-ahead"));
        forget_closed_project(&ctx, &app.session.project_closed, [sid, pid, aid]);
        let mut shown: Option<Shown> = ctx.data(|d| d.get_temp(sid));
        let now = fr.frame_at(view.time);
        let mut ahead = read_ahead(&ctx, playing, key, now, fr);
        let pending: Option<Pending> = ctx.data(|d| d.get_temp(pid));
        let mut busy = pending.is_some();
        if let Some((pkey, cancel, slot)) = pending {
            match slot.lock().ok().and_then(|mut s| s.take()) {
                // A read called off lands unshown; the read for the latest key starts below.
                Some(_) if cancel.load(Ordering::SeqCst) => {
                    ctx.data_mut(|d| d.remove::<Pending>(pid));
                    busy = false;
                }
                Some(img) => {
                    let tex = img.map(|ci| {
                        let wh = [ci.size[0] as u32, ci.size[1] as u32];
                        (crate::frames::load_fitted(&ctx, "footage-panel", ci, egui::TextureOptions::LINEAR), wh)
                    });
                    let done: Shown = (pkey, tex);
                    ctx.data_mut(|d| d.remove::<Pending>(pid));
                    busy = false;
                    // Playing, every read waits in the read-ahead for the due-frame pick below, so
                    // a frame due now isn't put up and then covered by an older one read ahead.
                    match &mut ahead {
                        Some((_, frames)) => frames.push(done),
                        None => {
                            ctx.data_mut(|d| d.insert_temp(sid, done.clone()));
                            shown = Some(done);
                        }
                    }
                }
                // A later time replaces the read: call it off, but wait for it to end, so footage
                // that decodes to the end anyway (stills, EXR, sequences) runs one read at a time.
                // (Playback lets it land, so the picture keeps moving when reads take longer than a frame.)
                None if pkey != key && !playing => cancel.store(true, Ordering::SeqCst),
                None => {}
            }
        }
        // The latest frame read ahead that the clock has got to goes up; older ones are dropped.
        if let Some(due) = ahead.as_mut().and_then(|(_, frames)| take_due(frames, key.1)) {
            ctx.data_mut(|d| d.insert_temp(sid, due.clone()));
            shown = Some(due);
        }
        // Playing reads ahead of the clock; paused, the frame at the panel's time.
        let up = shown.as_ref().is_some_and(|(k, _)| *k == key);
        let want = if playing { next_read(fr, ahead.as_ref().map(|(last, _)| fr.frame_at(Tick(last.1))), now, up, dur) } else { (!up).then_some(view.time) };
        // ponytail: a thread per read, as Project panel thumbnails do; a long-lived worker if spawning shows up in profiles.
        if !busy && let Some(at) = want {
            let (source, item, f, t) = (app.session.footage.clone(), view.item, f.clone(), at);
            let settings = app.session.project.settings.clone();
            let (cancel, slot) = (Arc::<AtomicBool>::default(), Arc::<Mutex<_>>::default());
            let (job_cancel, job_slot, wake, viewport) = (cancel.clone(), Arc::clone(&slot), ctx.clone(), ctx.viewport_id());
            let job = move || {
                let read = CancellableFootage { inner: source.as_ref(), cancel: job_cancel.clone(), pictured: None };
                // A decoder that panics (a damaged file) gives no frame instead of leaving the slot
                // empty, which would keep the panel waiting for this read for good.
                let img = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    footage_panel::frame_sized(&settings, &read, item, &f, t, size.map(|[w, h]| (w, h)))
                }))
                .ok()
                .flatten();
                let ci = img
                    .filter(|_| !job_cancel.load(Ordering::SeqCst))
                    .map(|img| egui::ColorImage::from_rgba_unmultiplied([img.width as usize, img.height as usize], &img.to_rgba8()));
                if let Ok(mut s) = job_slot.lock() {
                    *s = Some(ci);
                }
                wake.request_repaint_of(viewport);
            };
            let started = if cfg!(target_arch = "wasm32") {
                job();
                true
            } else {
                std::thread::Builder::new().name("footage-panel".into()).spawn(job).is_ok()
            };
            if started {
                ctx.data_mut(|d| d.insert_temp::<Pending>(pid, (key_at(at), cancel, slot)));
                // (Paused, there is no read-ahead.)
                let frames = ahead.map(|(_, frames)| frames).unwrap_or_default();
                ahead = playing.then(|| (key_at(at), frames));
            }
        }
        if let Some(a) = ahead {
            ctx.data_mut(|d| d.insert_temp(aid, a));
        }
        if let Some((tex, [w, h])) = shown.filter(|(k, _)| k.0 == view.item.0).and_then(|(_, tex)| tex) {
            let s = ((area.width() - 20.0) / w as f32).min((area.height() - 20.0) / h as f32).max(0.01);
            let r = Rect::from_center_size(area.center(), vec2(w as f32 * s, h as f32 * s));
            super::viewer::checker(&p.with_clip_rect(area), r);
            p.image(tex.id(), r, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
        }
    } else if let ItemKind::Solid(so) = &item.kind {
        let c = so.color;
        p.rect_filled(area.shrink(20.0), 0.0, Color32::from_rgb((c[0] * 255.0) as u8, (c[1] * 255.0) as u8, (c[2] * 255.0) as u8));
    } else {
        p.text(area.center(), Align2::CENTER_CENTER, tr("No video"), Tokens::ui(12.0), t.text_faint);
    }
    // Ruler: ticks, In/Out span, CTI; click or drag to scrub.
    let x_of = |tt: Tick| ruler.min.x + (tt.seconds() / dur.seconds().max(1e-9)) as f32 * ruler.width();
    p.rect_filled(ruler, 2.0, t.tl_ruler_bg);
    let secs = dur.seconds().max(0.001);
    let step = [0.04, 0.2, 1.0, 5.0, 10.0, 30.0, 60.0, 300.0].into_iter().find(|s| (secs / s) as f32 * 50.0 < ruler.width()).unwrap_or(600.0);
    let mut k = 0.0;
    while k <= secs {
        let x = ruler.min.x + (k / secs) as f32 * ruler.width();
        p.line_segment([pos2(x, ruler.max.y - 6.0), pos2(x, ruler.max.y)], Stroke::new(1.0, t.tl_ruler_tick));
        p.text(pos2(x + 2.0, ruler.min.y + 1.0), Align2::LEFT_TOP, kit::seconds(k), Tokens::ui(9.0), t.tl_ruler_text);
        k += step;
    }
    let (a, b) = (view.in_point.unwrap_or(Tick::ZERO), view.out_point.unwrap_or(dur));
    p.rect_filled(Rect::from_min_max(pos2(x_of(a), ruler.max.y - 4.0), pos2(x_of(b), ruler.max.y)), 0.0, t.work_area);
    let cx = x_of(view.time);
    p.line_segment([pos2(cx, ruler.min.y), pos2(cx, ruler.max.y)], Stroke::new(1.5, t.cti));
    let pos_id = egui::Id::unique("footage-play-clock");
    let resp = ui.interact(ruler, egui::Id::unique("footage-ruler"), Sense::click_and_drag());
    app.auto.add("footage.ruler", ruler, "Time ruler");
    if (resp.clicked() || resp.dragged())
        && let Some(pt) = resp.interact_pointer_pos()
    {
        let s = ((pt.x - ruler.min.x) / ruler.width()).clamp(0.0, 1.0) as f64 * dur.seconds();
        kit::exec(app, "footage.setTime", json!({"time": s}));
        // Playback goes on from the scrubbed time, without the frames read ahead before it.
        ctx.data_mut(|d| d.remove::<(f64, i64)>(pos_id));
        if app.session.state.footage_panel.as_ref().is_some_and(|v| v.time != view.time) {
            drop_read_ahead(&ctx);
        }
    }
    // Playback.
    if playing {
        // `footage.setTime` snaps to the nearest frame, so playback advances its own unsnapped
        // clock: adding one repaint's dt to the snapped time rounds back to the same frame
        // whenever dt is at most half a frame (60 Hz on 30 fps), and playback would stall.
        // The clock keeps the time it last wrote: a panel time that differs was set from outside
        // (a scrub, a script, an agent, another item), and playback restarts there.
        let frame = fr.frame_duration().seconds();
        // (The time now: a scrub this frame has moved it.)
        let now_t = app.session.state.footage_panel.as_ref().map_or(view.time, |v| v.time);
        let now = now_t.seconds();
        let clock: Option<f64> = ctx.data(|d| d.get_temp::<(f64, i64)>(pos_id)).filter(|&(_, wrote)| wrote == now_t.0).map(|(p, _)| p);
        let pos = clock.unwrap_or(now);
        // A running clock moves by the time since the last pass: it wakes on its own timer, after
        // which egui's `stable_dt` is only the predicted frame time. A restarted clock (Play, a
        // scrub) takes `stable_dt`, so the idle time before it isn't played.
        let dt = ctx.input(|i| if clock.is_some() { i.unstable_dt } else { i.stable_dt }).clamp(0.0, 0.1) as f64;
        let next = pos + dt;
        let next = if next >= dur.seconds() - frame { 0.0 } else { next };
        let _ = app.session.execute("footage.setTime", json!({"time": next}));
        let wrote = app.session.state.footage_panel.as_ref().map_or(now_t, |v| v.time);
        ctx.data_mut(|d| d.insert_temp(pos_id, (next, wrote.0)));
        // Repaint when the next frame is due: when the clock passes the midpoint `footage.setTime` rounds at.
        let due = ((next / frame).round() + 0.5) * frame - next;
        ctx.request_repaint_after(std::time::Duration::try_from_secs_f64(due).unwrap_or_default());
    }
    // Controls.
    let y = bar.min.y + 5.0;
    let mut x = bar.min.x + 10.0;
    p.text(
        pos2(x, bar.center().y),
        Align2::LEFT_CENTER,
        effectcraft_engine::commands::footage_panel::timecode(Some(&item), fr, fr.frame_at(view.time)),
        Tokens::mono(12.0),
        t.timecode,
    );
    x += 92.0;
    if kit::button(app, ui, Rect::from_min_size(pos2(x, y), vec2(54.0, 20.0)), "footage.play", if playing { "Pause" } else { "Play" }, false) {
        ctx.data_mut(|d| {
            d.insert_temp(play_id, !playing);
            d.remove::<(f64, i64)>(pos_id);
        });
    }
    x += 60.0;
    if kit::button(app, ui, Rect::from_min_size(pos2(x, y), vec2(28.0, 20.0)), "footage.setIn", "{", false) {
        kit::exec(app, "footage.setIn", json!({}));
    }
    x += 32.0;
    if kit::button(app, ui, Rect::from_min_size(pos2(x, y), vec2(28.0, 20.0)), "footage.setOut", "}", false) {
        kit::exec(app, "footage.setOut", json!({}));
    }
    x += 36.0;
    let span = format!("Δ {}", kit::seconds((b - a).seconds()));
    p.text(pos2(x, bar.center().y), Align2::LEFT_CENTER, span, Tokens::ui(11.0), t.text_dim);
    let comp_ok = app.session.active_comp_id().is_some();
    let target = app.session.active_comp_id().and_then(|c| app.session.project.item(c)).map(|i| i.name.clone()).unwrap_or_default();
    let ey = edit_row.min.y + 5.0;
    let bx = (edit_row.max.x - 238.0).max(edit_row.min.x + 10.0);
    if !target.is_empty() && bx > edit_row.min.x + 140.0 {
        p.text(pos2(bx - 8.0, edit_row.center().y), Align2::RIGHT_CENTER, tr_args("Edit Target: {}", &[&target]), Tokens::ui(11.0), t.text_dim);
    }
    if kit::button(app, ui, Rect::from_min_size(pos2(bx, ey), vec2(110.0, 20.0)), "footage.rippleInsertEdit", "Ripple Insert Edit", false) && comp_ok {
        kit::exec(app, "footage.rippleInsertEdit", json!({}));
    }
    if kit::button(app, ui, Rect::from_min_size(pos2(bx + 116.0, ey), vec2(110.0, 20.0)), "footage.overlayEdit", "Overlay Edit", true) && comp_ok {
        kit::exec(app, "footage.overlayEdit", json!({}));
    }
}
