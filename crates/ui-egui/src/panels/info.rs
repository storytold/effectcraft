//! Info panel: colour and position under the pointer, plus the current selection.

use crate::i18n::{tr, tr_args};
use egui::{Align2, Color32, Rect, pos2, vec2};

use crate::theme::Tokens;
use crate::{EffectcraftApp, a11y, widgets};

/// Keep a single hover request in flight. A moving pointer replaces an
/// obsolete request on the next repaint. The cache holds no texture alive.
#[cfg(not(target_arch = "wasm32"))]
mod hover {
    use super::{Color32, EffectcraftApp};
    use effectcraft_gpu::{DisplayFrame, Gpu};
    use std::sync::{Arc, Mutex, Weak, mpsc};

    struct Request {
        gpu: Gpu,
        frame: Arc<DisplayFrame>,
        index: usize,
        ctx: egui::Context,
    }

    struct Sample {
        frame: Weak<DisplayFrame>,
        index: usize,
        pixel: Option<Color32>,
    }

    #[derive(Default)]
    struct Slot {
        sender: Option<mpsc::SyncSender<Request>>,
        busy: bool,
        last: Option<Sample>,
    }

    fn worker(slot: Weak<Mutex<Slot>>) -> Option<mpsc::SyncSender<Request>> {
        let (send, receive) = mpsc::sync_channel::<Request>(1);
        std::thread::Builder::new()
            .name("viewer-pixel".into())
            .spawn(move || {
                loop {
                    let Request { gpu, frame, index, ctx } = match receive.recv_timeout(std::time::Duration::from_secs(5)) {
                        Ok(job) => job,
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            let Some(slot) = slot.upgrade() else { break };
                            let mut state = slot.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                            // The UI can have queued a job between timeout and lock.
                            if state.busy {
                                continue;
                            }
                            state.sender = None;
                            break;
                        }
                    };
                    let w = frame.width as usize;
                    // A device failure must not strand the slot in its busy state.
                    let pixel =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| gpu.read_display_pixel(&frame, (index % w) as u32, (index / w) as u32)))
                            .ok()
                            .flatten()
                            .map(|[r, g, b, a]| Color32::from_rgba_premultiplied(r, g, b, a));
                    let Some(slot) = slot.upgrade() else { break };
                    let mut state = slot.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                    state.busy = false;
                    state.last = Some(Sample { frame: Arc::downgrade(&frame), index, pixel });
                    drop(state);
                    ctx.request_repaint();
                }
            })
            .map_err(|e| log::warn!("GPU hover probe unavailable: {e}"))
            .ok()?;
        Some(send)
    }

    pub(super) fn pixel(app: &EffectcraftApp, ctx: &egui::Context, region: [f64; 4], point: [f64; 2]) -> Option<Color32> {
        let (id, key, frame) = app.viewer_native.as_ref()?;
        if app.viewer_shown != Some((Some(*id), *key)) || app.session.active_comp_id().map(|id| id.0) != Some(key.comp) {
            return None;
        }
        let index = super::super::fx_widgets::frame_pixel_index([frame.width as usize, frame.height as usize], region, point)?;
        let slot = ctx.data_mut(|d| d.get_temp_mut_or_default::<Arc<Mutex<Slot>>>(egui::Id::unique("info-gpu-hover")).clone());
        let mut state = slot.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(sample) = &state.last
            && sample.index == index
            && sample.frame.ptr_eq(&Arc::downgrade(frame))
        {
            return sample.pixel;
        }
        if !state.busy {
            if state.sender.is_none() {
                state.sender = worker(Arc::downgrade(&slot));
            }
            let job = Request { gpu: app.gpu.clone()?, frame: frame.clone(), index, ctx: ctx.clone() };
            if state.sender.as_ref()?.try_send(job).is_ok() {
                state.busy = true;
            } else {
                state.sender = None;
            }
        }
        None
    }
}

/// The Info panel: the colour and alpha under the pointer (sampled from the shown viewer frame,
/// read back for GPU frames) with its position and a swatch, then the selected layers, the current
/// time, the duration/In/Out of a single selected layer, the achieved preview frame rate, the
/// render time and queue state (when the preference asks for it) and the selected keyframe's
/// property, time and value. Read-only: it draws and scrolls but changes no document state.
pub fn show(app: &mut EffectcraftApp, ui: &mut egui::Ui, rect: Rect) {
    let t = app.tokens;
    let scroll = widgets::PanelScroll::begin(ui, egui::Id::unique("info-scroll"), rect);
    let rect = scroll.content;
    let p = ui.painter().with_clip_rect(rect);
    let x0 = rect.min.x + 12.0;
    let mut y = rect.min.y + 14.0 - scroll.offset;
    let comp_size = app.session.active_comp().map_or([1.0, 1.0], |c| [c.width as f32, c.height as f32]);
    let region = || super::viewer_tools::shown_region(ui.ctx(), comp_size);
    // 32 bpc (half-float frames): the frame's float values, straight colour as rendered (before
    // Project Settings ▸ HDR and the viewer's exposure), as After Effects shows them in 32 bpc.
    let floats = match (app.pointer_comp, app.viewer_f16()) {
        (Some([cx, cy]), Some(f)) => {
            let p = super::fx_widgets::frame_pixel_index(f.size(), region(), [cx as f64, cy as f64]).and_then(|i| f.pixel(i));
            let un = |p: [f32; 4]| {
                let a = p[3].clamp(0.0, 1.0);
                if a > 0.0 { [p[0] / a, p[1] / a, p[2] / a, a] } else { [0.0; 4] }
            };
            Some((p.map(un), (cx, cy)))
        }
        _ => None,
    };
    // Keep coordinates live during motion. Resume single-pixel probes
    // when the native frame settles, without a synchronous frame download.
    let defer_sample = cfg!(not(target_arch = "wasm32"))
        && app.pointer_comp.is_some()
        && app.viewer_on_gpu()
        && (app.playback.playing || app.ui.viewer.interacting || app.ui.viewer.property_interacting);
    #[cfg(target_arch = "wasm32")]
    if app.pointer_comp.is_some() && floats.is_none() {
        // The browser uses its existing asynchronous frame readback.
        app.viewer_pixels();
    }
    let (rgba, xy) = match (app.pointer_comp, &app.viewer_image) {
        _ if floats.is_some() => (None, floats.map(|(_, xy)| xy)),
        (Some([cx, cy]), _) if defer_sample => (None, Some((cx, cy))),
        (Some([cx, cy]), Some(img)) => (super::fx_widgets::frame_pixel(img, region(), [cx as f64, cy as f64]), Some((cx, cy))),
        #[cfg(not(target_arch = "wasm32"))]
        (Some([cx, cy]), None) if app.viewer_on_gpu() => (hover::pixel(app, ui.ctx(), region(), [cx as f64, cy as f64]), Some((cx, cy))),
        _ => (None, None),
    };
    let row = |p: &egui::Painter, y: f32, k: &str, v: String, col: Color32| {
        p.text(pos2(x0, y), Align2::LEFT_CENTER, k, Tokens::ui(12.0), col);
        p.text(pos2(x0 + 22.0, y), Align2::LEFT_CENTER, v, Tokens::mono(12.0), t.text);
    };
    let unpre = |c: Color32| -> [u8; 4] {
        let a = c.a();
        if a == 0 {
            [0, 0, 0, 0]
        } else {
            let f = |v: u8| ((v as u32 * 255 + a as u32 / 2) / a as u32).min(255) as u8;
            [f(c.r()), f(c.g()), f(c.b()), a]
        }
    };
    let (texts, swatch): ([String; 4], Option<[u8; 4]>) = match floats {
        Some((p, _)) => (p.unwrap_or([0.0; 4]).map(|v| format!("{v:.4}")), p.map(|p| p.map(|v| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8))),
        None if defer_sample => (std::array::from_fn(|_| "—".to_owned()), None),
        // An in-flight probe has no channel values yet. A transparent
        // black pixel is a valid result and must remain distinguishable.
        #[cfg(not(target_arch = "wasm32"))]
        None if xy.is_some() && app.viewer_on_gpu() && rgba.is_none() => (Default::default(), None),
        None => {
            let px = rgba.map(unpre).unwrap_or([0, 0, 0, 0]);
            (px.map(|v| format!("{v}")), rgba.map(|_| px))
        }
    };
    let [tr_, tg, tb, ta] = texts;
    // The panel paints its text, which assistive technology cannot see: each line is also a
    // read-out with the same words (a sentence a reader can speak: "Red: 128").
    let full = rect.width() - 24.0;
    let say = |key: &str, x: f32, y: f32, w: f32, text: &str| {
        a11y::readout(ui, egui::Id::unique(("info", key)), Rect::from_min_size(pos2(x, y - 8.0), vec2(w.max(24.0), 16.0)), text);
    };
    let half = rect.width() * 0.5 - 16.0;
    say("r", x0, y, half, &tr_args("Red: {}", &[&tr_]));
    say("g", x0, y + 18.0, half, &tr_args("Green: {}", &[&tg]));
    say("b", x0, y + 36.0, half, &tr_args("Blue: {}", &[&tb]));
    say("a", x0, y + 54.0, half, &tr_args("Alpha: {}", &[&ta]));
    row(&p, y, "R :", tr_, Color32::from_rgb(0xe0, 0x60, 0x60));
    row(&p, y + 18.0, "G :", tg, Color32::from_rgb(0x60, 0xd0, 0x60));
    row(&p, y + 36.0, "B :", tb, Color32::from_rgb(0x60, 0x90, 0xf0));
    row(&p, y + 54.0, "A :", ta, t.text_dim);
    let cx = rect.min.x + rect.width() * 0.5;
    if let Some((x, yy)) = xy {
        say("x", cx, y, half, &tr_args("X: {}", &[&format!("{x:.0}")]));
        say("y", cx, y + 18.0, half, &tr_args("Y: {}", &[&format!("{yy:.0}")]));
        p.text(pos2(cx, y), Align2::LEFT_CENTER, format!("X : {x:.0}"), Tokens::mono(12.0), t.text);
        p.text(pos2(cx, y + 18.0), Align2::LEFT_CENTER, format!("Y : {yy:.0}"), Tokens::mono(12.0), t.text);
    }
    if let Some(px) = swatch {
        let sw = egui::Rect::from_min_size(pos2(cx, y + 34.0), vec2(36.0, 30.0));
        p.rect_filled(sw, 3.0, Color32::from_rgb(px[0], px[1], px[2]));
        a11y::graphic(ui, egui::Id::unique(("info", "swatch")), sw, &tr_args("Color under the pointer: {}", &[&format!("{}, {}, {}", px[0], px[1], px[2])]));
    }
    y += 82.0;
    p.line_segment([pos2(rect.min.x + 8.0, y), pos2(rect.max.x - 8.0, y)], egui::Stroke::new(1.0, t.separator));
    y += 14.0;
    let mut bottom = y;
    let comp = app.session.active_comp_arc();
    if let Some(c) = comp {
        let sel: Vec<String> = app.session.state.selected_layers.iter().filter_map(|id| c.layer(*id)).map(|l| l.name.clone()).collect();
        let tc = crate::panels::timecode(&app.session, &c, app.session.time());
        let selection = if sel.is_empty() { tr("No layer selected").to_string() } else { sel.join(", ") };
        p.text(pos2(x0, y), Align2::LEFT_CENTER, &selection, Tokens::semibold(12.0), t.text);
        say("selection", x0, y, full, &tr_args("Selected layers: {}", &[&selection]));
        let time_line = tr_args("Time: {}", &[&tc]);
        p.text(pos2(x0, y + 18.0), Align2::LEFT_CENTER, &time_line, Tokens::ui(12.0), t.text_dim);
        say("time", x0, y + 18.0, full, &time_line);
        // One layer selected: Duration, In and Out like AE's Info panel.
        let mut ly = y + 36.0;
        if let [id] = app.session.state.selected_layers.as_slice()
            && let Some(l) = c.layer(*id)
        {
            let tc = |t| crate::panels::timecode(&app.session, &c, t);
            let lines = [
                // A length, so no start-timecode offset.
                format!("Duration: {}", {
                    let fr = c.frame_rate;
                    let n = fr.frame_at(l.out_point) - fr.frame_at(l.in_point);
                    let s = effectcraft_engine::time::format_timecode_frames(n, fr, fr.supports_drop_frame());
                    if fr.supports_drop_frame() { s } else { s.replace(';', ":") }
                }),
                format!("In: {}, Out: {}", tc(l.in_point), tc(effectcraft_engine::time::Tick(l.out_point.0 - c.frame_duration().0))),
            ];
            for (k, line) in lines.into_iter().enumerate() {
                p.text(pos2(x0, ly), Align2::LEFT_CENTER, &line, Tokens::ui(12.0), t.text_dim);
                say(if k == 0 { "duration" } else { "inout" }, x0, ly, full, &line);
                ly += 18.0;
            }
        }
        // While a preview plays: the frame rate it achieves and whether that is real time.
        if let (Some(fps), Some(rt)) = (app.playback.achieved_fps(), app.playback.real_time()) {
            let note = if rt { "real-time" } else { "not real-time" };
            p.text(pos2(x0, ly), Align2::LEFT_CENTER, format!("{fps:.2} fps ({note})"), Tokens::ui(11.5), if rt { t.text_dim } else { t.warning });
            say("fps", x0, ly, full, &format!("{fps:.2} fps ({note})"));
            app.auto.add("info.previewFps", Rect::from_min_size(pos2(x0, ly - 8.0), vec2(200.0, 16.0)), &format!("{fps:.2} fps ({note})"));
            ly += 18.0;
        }
        // Settings ▸ Composition ▸ Show Rendering Progress in Info Panel.
        if app.session.prefs.composition.show_rendering_progress {
            let ms = app.frame_render_ms().map_or_else(|| "–".to_owned(), |ms| format!("{ms:.0}"));
            let rq = app.session.render_job.as_ref().map(|_| "  •  Rendering queue…").unwrap_or("");
            let render_line = tr_args("Render: {} ms  •  UI {} fps{}", &[&ms, &format!("{:.0}", app.fps), &rq]);
            p.text(pos2(x0, ly), Align2::LEFT_CENTER, &render_line, Tokens::ui(11.5), t.text_faint);
            say("render", x0, ly, full, &render_line);
        }
        if !app.session.state.selected_keys.is_empty() {
            // One key: its property, time and value (as After Effects' Info panel shows them).
            let sel = &app.session.state.selected_keys;
            let one = match sel.as_slice() {
                [k] => c.layer(k.layer).and_then(|l| {
                    let pr = l.props.find(k.prop)?;
                    let key = pr.keys.iter().find(|x| x.time == k.time)?;
                    let tc = crate::panels::timecode(&app.session, &c, l.comp_time(k.time));
                    let v = match &key.value {
                        effectcraft_engine::keyframe::Value::Scalar(v) => format!("{v:.2}"),
                        effectcraft_engine::keyframe::Value::Vec2(v) => format!("{:.1}, {:.1}", v[0], v[1]),
                        effectcraft_engine::keyframe::Value::Vec3(v) => format!("{:.1}, {:.1}, {:.1}", v[0], v[1], v[2]),
                        _ => String::new(),
                    };
                    Some(format!("{}  {tc}  {v}", pr.name).trim_end().to_string())
                }),
                _ => None,
            };
            let line = one.unwrap_or_else(|| format!("{} keyframes selected", sel.len()));
            p.text(pos2(x0, ly + 18.0), Align2::LEFT_CENTER, &line, Tokens::ui(11.5), t.text_dim);
            say("keys", x0, ly + 18.0, full, &line);
        }
        bottom = ly + 30.0;
    }
    let content = bottom - (rect.min.y - scroll.offset);
    scroll.end(ui, &mut app.auto, "info.scroll", content, &t);
}
