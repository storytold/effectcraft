//! The logic-only / UI-pass split: queue work in `tick`, input, layout and setup in `draw`.
//!
//! The driver mirrors eframe's order for a hidden window: `raw_input_hook` prepares the raw
//! input, a logic-only iteration runs `tick`, and a forced pass runs `draw` with the same
//! prepared input. Nothing may depend on `current_pass_index`, which is zero in both.

use super::*;
use effectcraft_engine::config::{ConfigStore, MemoryConfig};

fn app_with_comp() -> EffectcraftApp {
    let mut session = Session::default();
    session.execute("comp.new", json!({"name": "Lifecycle", "width": 64, "height": 36, "duration": 1})).unwrap();
    session.execute("layer.newSolid", json!({"color": "#ff0000"})).unwrap();
    let mut app = EffectcraftApp::new(session);
    app.ui.start_screen = false;
    app.ui.show_menu_bar = false;
    app.use_manual_clock();
    app
}

fn raw(size: egui::Vec2) -> egui::RawInput {
    egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)), ..Default::default() }
}

fn tick_with(app: &mut EffectcraftApp, ctx: &egui::Context, frame: &eframe::Frame, raw: &egui::RawInput) -> egui::LogicOutput {
    ctx.run_logic(raw, |ctx| app.logic_pass(ctx, frame))
}

/// A context with the runtime installed, as the app's window has it.
fn headless() -> egui::Context {
    let ctx = egui::Context::default();
    crate::framework::install_headless(&ctx);
    ctx
}

fn hidden_tick(app: &mut EffectcraftApp, ctx: &egui::Context, frame: &eframe::Frame) {
    let _ = tick_with(app, ctx, frame, &raw(egui::vec2(800.0, 480.0)));
}

/// One host iteration that ends in a UI pass (the forced hidden pass, or a visible frame).
fn pass(app: &mut EffectcraftApp, ctx: &egui::Context, frame: &eframe::Frame, raw: &mut egui::RawInput) -> egui::FullOutput {
    eframe::App::raw_input_hook(app, ctx, raw);
    let mut out = ctx.run_ui(raw.take(), |ui| app.draw(ui, frame));
    out.textures_delta.clear();
    out
}

fn ready(app: &mut EffectcraftApp, ctx: &egui::Context, frame: &eframe::Frame) -> DrawGeometry {
    // The first pass installs the fonts, the second draws with them.
    for _ in 0..3 {
        let mut raw = raw(egui::vec2(800.0, 480.0));
        pass(app, ctx, frame, &mut raw);
    }
    assert!(app.is_ready(), "fonts are ready after the warm-up passes");
    app.draw_geometry().expect("a completed pass records its geometry")
}

fn send(app: &mut EffectcraftApp, method: &str, params: serde_json::Value) -> std::sync::mpsc::Receiver<serde_json::Value> {
    let (request, reply) = ControlRequest::new(method, params);
    let (tx, rx) = std::sync::mpsc::channel();
    tx.send(request).unwrap();
    app.control_rx = Some(rx);
    reply
}

#[test]
fn a_logic_only_tick_installs_no_fonts_and_records_no_geometry() {
    let ctx = headless();
    let frame = eframe::Frame::_new_kittest();
    let mut app = app_with_comp();
    hidden_tick(&mut app, &ctx, &frame);
    assert!(!app.is_ready(), "fonts need a real pass, not a logic-only tick");
    assert!(app.draw_geometry().is_none(), "a logic-only tick is not a frame");
    assert_eq!(app.ui_passes(), 0);
}

#[test]
fn a_control_command_that_needs_no_ui_completes_without_a_pass() {
    let ctx = headless();
    let frame = eframe::Frame::_new_kittest();
    let mut app = app_with_comp();
    let reply = send(&mut app, "engine.execute", json!({"command": "comp.new", "params": {"name": "Queued", "width": 32, "height": 18, "duration": 1}}));
    hidden_tick(&mut app, &ctx, &frame);
    let value = reply.try_recv().expect("a command that needs no UI is answered by the tick");
    assert_eq!(value["ok"], true, "{value}");
    assert_eq!(app.ui_passes(), 0);
}

/// A `comp.new` request named `name`, sent on `tx`; its reply, and its abandoned flag.
fn queue_comp(
    tx: &std::sync::mpsc::Sender<ControlRequest>,
    name: &str,
) -> (std::sync::mpsc::Receiver<serde_json::Value>, std::sync::Arc<std::sync::atomic::AtomicBool>) {
    let (request, reply) =
        ControlRequest::new("engine.execute", json!({"command": "comp.new", "params": {"name": name, "width": 8, "height": 8, "duration": 1}}));
    let abandoned = request.abandoned.clone();
    tx.send(request).unwrap();
    (reply, abandoned)
}

/// The names of the project's comps, oldest first.
fn comp_names(app: &EffectcraftApp) -> Vec<String> {
    app.session.project.items.values().filter(|i| i.as_comp().is_some()).map(|i| i.name.clone()).collect()
}

fn has_comp(app: &EffectcraftApp, name: &str) -> bool {
    comp_names(app).iter().any(|n| n == name)
}

/// #3328: a request whose sender stopped waiting (the control server's timeout) before it ran
/// is not run; the ones around it are.
#[test]
fn a_control_request_nobody_waits_for_is_not_run() {
    let ctx = egui::Context::default();
    let frame = eframe::Frame::_new_kittest();
    let mut app = app_with_comp();
    let (tx, rx) = std::sync::mpsc::channel();
    app.control_rx = Some(rx);
    let (first, _) = queue_comp(&tx, "Before");
    let (gone, abandoned) = queue_comp(&tx, "Abandoned");
    abandoned.store(true, std::sync::atomic::Ordering::SeqCst);
    let (last, _) = queue_comp(&tx, "After");
    hidden_tick(&mut app, &ctx, &frame);
    assert!(has_comp(&app, "Before") && has_comp(&app, "After"));
    assert!(!has_comp(&app, "Abandoned"), "the abandoned request did not run");
    assert!(gone.try_recv().is_err(), "and is not answered");
    assert_eq!(first.try_recv().unwrap()["ok"], true);
    assert_eq!(last.try_recv().unwrap()["ok"], true);
}

/// #3328: once a tick's time for control requests is spent, the rest run on the next ticks,
/// in their order, ahead of requests that came later; the window paints in between.
#[test]
fn control_requests_over_a_ticks_budget_wait_for_the_next_tick_in_order() {
    let ctx = egui::Context::default();
    let frame = eframe::Frame::_new_kittest();
    let mut app = app_with_comp();
    app.control_budget = std::time::Duration::ZERO;
    let (tx, rx) = std::sync::mpsc::channel();
    app.control_rx = Some(rx);
    let names = ["One", "Two", "Three"];
    let replies: Vec<_> = names.iter().map(|n| queue_comp(&tx, n).0).collect();
    hidden_tick(&mut app, &ctx, &frame);
    assert!(has_comp(&app, "One") && !has_comp(&app, "Two"), "one request per tick at a zero budget");
    assert_eq!(app.control_backlog.len(), 2);
    let (later, _) = queue_comp(&tx, "Later");
    hidden_tick(&mut app, &ctx, &frame);
    assert!(has_comp(&app, "Two") && !has_comp(&app, "Three") && !has_comp(&app, "Later"), "the backlog first");
    hidden_tick(&mut app, &ctx, &frame);
    hidden_tick(&mut app, &ctx, &frame);
    assert!(has_comp(&app, "Three") && has_comp(&app, "Later"));
    let order: Vec<String> = comp_names(&app).into_iter().filter(|n| names.contains(&n.as_str()) || n == "Later").collect();
    assert_eq!(order, ["One", "Two", "Three", "Later"]);
    for reply in replies.iter().chain([&later]) {
        assert_eq!(reply.try_recv().unwrap()["ok"], true);
    }
}

#[test]
fn a_pass_that_cannot_draw_receives_no_synthetic_input() {
    let ctx = headless();
    let frame = eframe::Frame::_new_kittest();
    let mut app = app_with_comp();
    assert!(!app.is_ready(), "a fresh app installs its fonts in its first pass");
    let reply = send(&mut app, "ui.click", json!({"x": 40, "y": 40}));
    hidden_tick(&mut app, &ctx, &frame);
    assert!(reply.try_recv().is_err(), "a click is not answered before its UI pass");
    // The font-install pass cannot draw. It must not receive the click: `run_ui` applies what
    // the hook feeds, and a batch cannot be put back without applying its pointer state twice.
    let mut setup = raw(egui::vec2(800.0, 480.0));
    eframe::App::raw_input_hook(&mut app, &ctx, &mut setup);
    assert!(setup.events.is_empty(), "a pass that cannot draw gets no synthetic input");
    assert_eq!(app.synthetic.len(), 5, "the whole gesture still waits for a drawing pass");
    assert!(app.pending_synthetic_events().is_empty());
    let mut setup_pass = ctx.run_ui(setup.take(), |ui| app.draw(ui, &frame));
    setup_pass.textures_delta.clear();
    // The font install asks egui for a discard pass, which draws with the fonts and gets no input.
    assert!(app.is_ready(), "the frame that installs the fonts draws in its discard pass");
    assert_eq!(app.synthetic.len(), 5, "the discard pass got no synthetic input: the whole gesture still waits");
    // Once fonts are ready the click reaches the UI exactly once, one event per pass.
    let mut passes = 0;
    while reply.try_recv().is_err() {
        passes += 1;
        assert!(passes < 40, "the click must be applied within a few passes");
        let mut raw = raw(egui::vec2(800.0, 480.0));
        pass(&mut app, &ctx, &frame, &mut raw);
    }
    assert!(reply.try_recv().is_err(), "the reply is sent once");
    assert!(app.pending_synthetic_events().is_empty());
    assert!(app.synthetic.is_empty(), "every event was applied once");
}

#[test]
fn one_pending_synthetic_batch_is_never_duplicated_while_hidden() {
    let ctx = headless();
    let frame = eframe::Frame::_new_kittest();
    let mut app = app_with_comp();
    ready(&mut app, &ctx, &frame);
    let reply = send(&mut app, "ui.click", json!({"x": 40, "y": 40}));
    hidden_tick(&mut app, &ctx, &frame);
    assert!(reply.try_recv().is_err(), "a click is not answered before its UI pass");
    // Several hidden host iterations: eframe keeps the first prepared input; only its one
    // event may reach the raw input, and a later hook must not add another.
    let mut first = raw(egui::vec2(800.0, 480.0));
    eframe::App::raw_input_hook(&mut app, &ctx, &mut first);
    assert_eq!(first.events.len(), 1, "the first event of the gesture is fed");
    let mut second = raw(egui::vec2(800.0, 480.0));
    eframe::App::raw_input_hook(&mut app, &ctx, &mut second);
    assert!(second.events.is_empty(), "an unapplied batch blocks the next event");
    assert_eq!(app.pending_synthetic_events().len(), 1);
    // The pass that applies the batch acknowledges it once; it is never fed again.
    pass(&mut app, &ctx, &frame, &mut first);
    assert!(app.pending_synthetic_events().is_empty());
    // Drive real passes until the gesture is applied: exactly one reply, no lost events.
    let mut passes = 0;
    while reply.try_recv().is_err() {
        passes += 1;
        assert!(passes < 40, "the click must be applied within a few passes");
        let mut raw = raw(egui::vec2(800.0, 480.0));
        pass(&mut app, &ctx, &frame, &mut raw);
    }
    assert!(app.pending_synthetic_events().is_empty());
    assert!(app.synthetic.is_empty());
    assert!(reply.try_recv().is_err(), "the reply is sent once");
}

#[test]
fn geometry_epoch_tracks_size_and_scale_but_not_window_position() {
    let ctx = headless();
    let frame = eframe::Frame::_new_kittest();
    let mut app = app_with_comp();
    let first = ready(&mut app, &ctx, &frame);
    let mut moved = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::pos2(120.0, 80.0), first.rect.size())), ..Default::default() };
    pass(&mut app, &ctx, &frame, &mut moved);
    assert_eq!(app.draw_geometry().unwrap().epoch, first.epoch, "moving the window does not change a capture");
    let mut resized = raw(egui::vec2(1024.0, 640.0));
    pass(&mut app, &ctx, &frame, &mut resized);
    let after_resize = app.draw_geometry().unwrap();
    assert!(after_resize.epoch > first.epoch, "a resize advances the epoch");
    let mut back = raw(egui::vec2(800.0, 480.0));
    pass(&mut app, &ctx, &frame, &mut back);
    assert!(app.draw_geometry().unwrap().epoch > after_resize.epoch, "changing back is another change, not the old epoch");
}

#[test]
fn only_a_viewer_that_draws_records_a_prefetch_scale() {
    let ctx = headless();
    let frame = eframe::Frame::_new_kittest();
    let mut app = app_with_comp();
    ready(&mut app, &ctx, &frame);
    assert!(app.last_viewer_scale.is_some(), "the visible viewer recorded the scale it drew at");
    // The Home screen draws no viewer: the old comp's scale must not keep idle prefetch alive.
    app.ui.start_screen = true;
    let mut input = raw(egui::vec2(800.0, 480.0));
    pass(&mut app, &ctx, &frame, &mut input);
    assert!(app.last_viewer_scale.is_none(), "no viewer drew, so there is no scale to prefetch at");
    // Back to the comp: the next pass records it again.
    app.ui.start_screen = false;
    let mut input = raw(egui::vec2(800.0, 480.0));
    pass(&mut app, &ctx, &frame, &mut input);
    assert!(app.last_viewer_scale.is_some());
}

#[test]
fn playback_advances_on_a_logic_only_tick() {
    let ctx = headless();
    let frame = eframe::Frame::_new_kittest();
    let mut app = app_with_comp();
    app.playback.playing = true;
    app.playback.plan = Some(effectcraft_engine::preview::PreviewPlan {
        start: 1,
        end: 1,
        first: 1,
        step: 1,
        fps: 24.0,
        looping: false,
        cache_first: false,
        video: false,
        audio: false,
        origin: Tick::ZERO,
    });
    app.playback.start_wall = 0.0;
    app.playback.start_frame = 1;
    app.clock_mut().advance(1.0);
    hidden_tick(&mut app, &ctx, &frame);
    assert!(!app.playback.playing, "a one-frame preview ends without any UI pass");
    assert_eq!(app.playback.audio_frame, Some(1), "the audio-only playhead reached the plan's end");
    assert_eq!(app.ui_passes(), 0);
}

#[test]
fn workspace_layout_autosave_writes_on_a_hidden_tick() {
    let store = Arc::new(MemoryConfig::default());
    let mut app = EffectcraftApp::new(Session { config: Some(store.clone()), ..Default::default() });
    app.ui.start_screen = false;
    app.use_manual_clock();
    app.ui.focused = PanelKind::Timeline;
    app.clock_mut().advance(2.0);
    let ctx = headless();
    let frame = eframe::Frame::_new_kittest();
    hidden_tick(&mut app, &ctx, &frame);
    assert!(store.read(WORKSPACES_FILE).is_some(), "the layout is saved while the window is hidden");
    assert_eq!(app.ui_passes(), 0);
}

/// Whether a frame running `f` asked the root window to close.
#[cfg(not(target_arch = "wasm32"))]
fn asks_to_close(ctx: &egui::Context, mut f: impl FnMut(&egui::Context)) -> bool {
    let mut out = ctx.run_ui(raw(egui::vec2(800.0, 480.0)), |ui| f(ui.ctx()));
    out.textures_delta.clear();
    out.viewport_output.get(&egui::ViewportId::ROOT).is_some_and(|v| v.commands.contains(&egui::ViewportCommand::Close))
}

#[test]
#[cfg(not(target_arch = "wasm32"))]
fn restart_to_update_with_unsaved_changes_opens_the_unsaved_changes_prompt() {
    let ctx = headless();
    let frame = eframe::Frame::_new_kittest();
    let mut app = app_with_comp();
    assert!(app.session.is_dirty(), "creating a comp and a layer leaves unsaved changes");
    app.updates_rt.manual_window_open = true;
    assert!(asks_to_close(&ctx, |ctx| updates_ui::restart_to_update(&mut app.updates_rt, ctx, false)), "the window is asked to close");
    assert!(!app.updates_rt.manual_window_open, "the modal result dialog closes");
    let mut raw = raw(egui::vec2(800.0, 480.0));
    raw.viewports.insert(egui::ViewportId::ROOT, egui::ViewportInfo { events: vec![egui::ViewportEvent::Close], ..Default::default() });
    let out = tick_with(&mut app, &ctx, &frame, &raw);
    assert!(app.dialog.is_some(), "the close opens the unsaved-changes prompt");
    assert!(out.viewport_commands.values().flatten().any(|c| matches!(c, egui::ViewportCommand::CancelClose)));
}

#[test]
#[cfg(not(target_arch = "wasm32"))]
fn restart_to_update_with_nothing_unsaved_leaves_the_close_to_the_updater() {
    let ctx = headless();
    let mut app = app_with_comp();
    app.updates_rt.manual_window_open = true;
    assert!(!asks_to_close(&ctx, |ctx| updates_ui::restart_to_update(&mut app.updates_rt, ctx, true)));
    assert!(app.updates_rt.manual_window_open, "the result dialog stays until the updater closes the app");
}

#[test]
#[cfg(not(target_arch = "wasm32"))]
fn restart_to_update_with_the_startup_prompt_open_leaves_the_window_open() {
    let ctx = headless();
    let mut app = app_with_comp();
    app.updates_rt.updater.offer(craft_update::Release {
        tag: "v99.0.0".into(),
        version: craft_update::parse_version("99.0.0"),
        name: "EffectCraft 99.0.0".into(),
        html_url: "https://github.com/storytold/effectcraft/releases/tag/v99.0.0".into(),
        ..Default::default()
    });
    // The offer reads on a thread whether this copy installs itself; a tick opens the prompt with its answer.
    for _ in 0..400 {
        if app.updates_rt.updater.prompt_open() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
        app.updates_rt.updater.tick(&ctx);
    }
    assert!(app.updates_rt.updater.prompt_open());
    app.updates_rt.manual_window_open = true;
    assert!(!asks_to_close(&ctx, |ctx| updates_ui::restart_to_update(&mut app.updates_rt, ctx, false)), "the prompt carries the restart");
    assert!(!app.updates_rt.manual_window_open, "the result dialog closes");
    assert!(app.updates_rt.updater.prompt_open(), "the prompt stays");
}

#[test]
fn the_close_guard_answers_a_close_request_without_a_pass() {
    let ctx = headless();
    let frame = eframe::Frame::_new_kittest();
    let mut app = app_with_comp();
    assert!(app.session.is_dirty(), "creating a comp and a layer leaves unsaved changes");
    let mut raw = raw(egui::vec2(800.0, 480.0));
    raw.viewports.insert(egui::ViewportId::ROOT, egui::ViewportInfo { events: vec![egui::ViewportEvent::Close], ..Default::default() });
    let out = tick_with(&mut app, &ctx, &frame, &raw);
    assert!(app.dialog.is_some(), "a hidden close request opens the unsaved-changes prompt");
    let cancel = out.viewport_commands.values().flatten().any(|c| matches!(c, egui::ViewportCommand::CancelClose));
    assert!(cancel, "the window stays open while the prompt is asking");
    assert_eq!(app.ui_passes(), 0);
}

#[test]
#[cfg(not(target_arch = "wasm32"))]
fn the_update_result_dialog_shows_every_status_but_idle() {
    use craft_update::updater::Status;
    let shown = [Status::Failed("offline".into())];
    for status in &shown {
        assert!(updates_ui::result_window_open(false, status, false), "{status:?} opens the dialog without a requested check");
    }
    assert!(!updates_ui::result_window_open(false, &Status::Idle, false));
    assert!(!updates_ui::result_window_open(true, &Status::Idle, false), "a check that found a release closes it");
    assert!(updates_ui::result_window_open(true, &Status::Idle, true), "a queued check keeps it open");
    assert!(!updates_ui::result_window_open(false, &Status::Idle, true), "a queued check does not open it");
}

// ---------------------------------------------------------------- screenshots

fn screenshot_request(app: &mut EffectcraftApp, ctx: &egui::Context, path: Option<&str>, target: ShotTarget) -> std::sync::mpsc::Receiver<serde_json::Value> {
    let (tx, rx) = std::sync::mpsc::channel();
    app.admit_screenshot(ctx, path.map(str::to_string), target, tx);
    rx
}

fn shot_callbacks(out: &egui::LogicOutput) -> Vec<egui::ScreenshotCallback> {
    out.viewport_commands
        .values()
        .flatten()
        .filter_map(|c| match c {
            egui::ViewportCommand::Screenshot(cb) => Some(cb.clone()),
            _ => None,
        })
        .collect()
}

/// Three settled passes and the settle delay, then the tick that issues the capture.
fn issue_shot(app: &mut EffectcraftApp, ctx: &egui::Context, frame: &eframe::Frame) -> egui::ScreenshotCallback {
    issue_shot_at(app, ctx, frame, egui::vec2(800.0, 480.0))
}

fn issue_shot_at(app: &mut EffectcraftApp, ctx: &egui::Context, frame: &eframe::Frame, size: egui::Vec2) -> egui::ScreenshotCallback {
    for _ in 0..SCREENSHOT_SETTLE_PASSES {
        let mut raw = raw(size);
        pass(app, ctx, frame, &mut raw);
    }
    app.clock_mut().advance(SCREENSHOT_SETTLE_S + 0.01);
    let out = tick_with(app, ctx, frame, &raw(size));
    let cbs = shot_callbacks(&out);
    assert_eq!(cbs.len(), 1, "one settled screenshot is issued once");
    cbs.into_iter().next().unwrap()
}

fn image(width: usize, height: usize) -> Arc<egui::ColorImage> {
    Arc::new(egui::ColorImage::new([width, height], vec![egui::Color32::from_rgb(10, 20, 30); width.checked_mul(height).unwrap()]))
}

/// #3253 review: a script waits on a file dialog while the window is hidden. File dialogs are
/// served in a UI pass, so the app asks for one until the dialog is shown; a hidden window with
/// nothing waiting stays quiet.
#[test]
fn a_script_file_dialog_asks_for_a_pass_while_the_window_is_hidden() {
    use effectcraft_engine::scriptui::{FileDialogKind, ScriptFileDialog};
    let ctx = headless();
    let frame = eframe::Frame::_new_kittest();
    let mut app = app_with_comp();
    ready(&mut app, &ctx, &frame);
    let asks =
        |out: &egui::LogicOutput| out.viewport_commands.values().flatten().filter(|c| matches!(c, egui::ViewportCommand::RequestPaintWhileHidden)).count();
    let size = egui::vec2(800.0, 480.0);
    assert_eq!(asks(&tick_with(&mut app, &ctx, &frame, &raw(size))), 0, "nothing waits: a hidden window stays quiet");
    app.session.script_ui.file_dialogs.push(ScriptFileDialog {
        id: 1,
        host: 1,
        kind: FileDialogKind::Open,
        prompt: String::new(),
        exts: vec![],
        label: String::new(),
        any: true,
        many: false,
        start: String::new(),
        shown: false,
    });
    assert_eq!(asks(&tick_with(&mut app, &ctx, &frame, &raw(size))), 1, "a script waits for its dialog: the hidden window paints");
    if let Some(d) = app.session.script_ui.file_dialogs.first_mut() {
        d.shown = true;
    }
    assert_eq!(asks(&tick_with(&mut app, &ctx, &frame, &raw(size))), 0, "the dialog is shown: no more passes asked for");
}

#[test]
fn a_screenshot_is_issued_only_after_settled_passes_and_writes_from_the_tick() {
    let ctx = headless();
    let frame = eframe::Frame::_new_kittest();
    let mut app = app_with_comp();
    ready(&mut app, &ctx, &frame);
    let path = std::env::temp_dir().join(format!("effectcraft-shot-{}-ok.png", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let reply = screenshot_request(&mut app, &ctx, path.to_str(), ShotTarget::Window);
    // Not settled: a tick issues nothing and asks for passes instead.
    let out = tick_with(&mut app, &ctx, &frame, &raw(egui::vec2(800.0, 480.0)));
    assert!(shot_callbacks(&out).is_empty(), "no capture before the UI settles");
    assert_eq!(out.viewport_commands.values().flatten().filter(|c| matches!(c, egui::ViewportCommand::RequestPaintWhileHidden)).count(), 1);
    let cb = issue_shot(&mut app, &ctx, &frame);
    assert!(reply.try_recv().is_err(), "the callback must not write or reply itself");
    cb.complete(image(800, 480));
    hidden_tick(&mut app, &ctx, &frame);
    let value = reply.try_recv().expect("the tick drains the completed slot and replies");
    assert_eq!(value["ok"], true, "{value}");
    assert!(path.exists(), "{value}");
    assert_eq!(value["result"]["width"], 800);
    assert_eq!(value["result"]["height"], 480);
    assert_eq!(app.shot_bytes, 0, "the reservation is released");
    let _ = std::fs::remove_file(&path);
}

#[test]
fn a_resize_between_issue_and_completion_rejects_the_pixels_and_retries() {
    let ctx = headless();
    let frame = eframe::Frame::_new_kittest();
    let mut app = app_with_comp();
    ready(&mut app, &ctx, &frame);
    let path = std::env::temp_dir().join(format!("effectcraft-shot-{}-retry.png", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let reply = screenshot_request(&mut app, &ctx, path.to_str(), ShotTarget::Window);
    let first = issue_shot(&mut app, &ctx, &frame);
    let size = egui::vec2(1024.0, 640.0);
    let mut resized = raw(size);
    pass(&mut app, &ctx, &frame, &mut resized);
    first.complete(image(800, 480));
    let _ = tick_with(&mut app, &ctx, &frame, &raw(size));
    assert!(reply.try_recv().is_err(), "pixels from the old surface epoch are discarded");
    assert!(!path.exists(), "a stale image is never written");
    // The retry is issued against the new geometry and the new image is accepted.
    let second = issue_shot_at(&mut app, &ctx, &frame, size);
    second.complete(image(1024, 640));
    let _ = tick_with(&mut app, &ctx, &frame, &raw(size));
    let value = reply.try_recv().expect("the retried capture replies");
    assert_eq!(value["ok"], true, "{value}");
    assert_eq!(value["result"]["width"], 1024);
    let _ = std::fs::remove_file(&path);
}

#[test]
fn screenshot_admission_bounds_requests_and_a_timeout_releases_its_reservation() {
    let ctx = headless();
    let frame = eframe::Frame::_new_kittest();
    let mut app = app_with_comp();
    ready(&mut app, &ctx, &frame);
    let mut replies = Vec::new();
    for _ in 0..MAX_PENDING_SHOTS {
        replies.push(screenshot_request(&mut app, &ctx, None, ShotTarget::Rect([0.0, 0.0, 4.0, 4.0])));
    }
    let refused = screenshot_request(&mut app, &ctx, None, ShotTarget::Rect([0.0, 0.0, 4.0, 4.0]));
    let value = refused.try_recv().expect("the fifth request is refused immediately");
    assert_eq!(value["ok"], false, "{value}");
    // Every queued request times out on a hidden window that presents no frame; each one
    // releases its reservation exactly once.
    app.clock_mut().advance(SCREENSHOT_TIMEOUT_S + 1.0);
    hidden_tick(&mut app, &ctx, &frame);
    for reply in replies {
        let value = reply.try_recv().expect("a timed-out request gets an actionable reply");
        assert_eq!(value["ok"], false, "{value}");
        assert!(value["error"].as_str().is_some_and(|e| e.contains("no frame")), "{value}");
    }
    assert_eq!(app.shot_bytes, 0);
    assert!(app.pending_screenshots.is_empty());
}

#[test]
fn a_late_callback_after_cancellation_writes_nothing_and_replies_once() {
    let ctx = headless();
    let frame = eframe::Frame::_new_kittest();
    let mut app = app_with_comp();
    ready(&mut app, &ctx, &frame);
    let path = std::env::temp_dir().join(format!("effectcraft-shot-{}-late.png", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let reply = screenshot_request(&mut app, &ctx, path.to_str(), ShotTarget::Window);
    let late = issue_shot(&mut app, &ctx, &frame);
    app.clock_mut().advance(SCREENSHOT_TIMEOUT_S + 1.0);
    hidden_tick(&mut app, &ctx, &frame);
    let timeout = reply.try_recv().expect("the request times out");
    assert_eq!(timeout["ok"], false, "{timeout}");
    late.complete(image(800, 480));
    hidden_tick(&mut app, &ctx, &frame);
    assert!(reply.try_recv().is_err(), "a late completion sends no second reply");
    assert!(!path.exists(), "a late completion writes no file");
    assert_eq!(app.shot_bytes, 0);
}

/// Every repaint delay requested on `ctx` (what a host uses to wake the app).
fn wake_requests(ctx: &egui::Context) -> Arc<std::sync::Mutex<Vec<std::time::Duration>>> {
    let wakes: Arc<std::sync::Mutex<Vec<std::time::Duration>>> = Arc::default();
    let record = Arc::clone(&wakes);
    ctx.set_repaint_observer(move |i| record.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(i.delay));
    wakes
}

#[test]
fn an_issued_capture_schedules_a_wake_up_for_its_deadline() {
    let ctx = headless();
    let frame = eframe::Frame::_new_kittest();
    let mut app = app_with_comp();
    ready(&mut app, &ctx, &frame);
    let reply = screenshot_request(&mut app, &ctx, None, ShotTarget::Window);
    for _ in 0..SCREENSHOT_SETTLE_PASSES {
        let mut raw = raw(egui::vec2(800.0, 480.0));
        pass(&mut app, &ctx, &frame, &mut raw);
    }
    app.clock_mut().advance(SCREENSHOT_SETTLE_S + 0.01);
    // Record the repaint requests of the tick that issues the capture only.
    let wakes = wake_requests(&ctx);
    let out = tick_with(&mut app, &ctx, &frame, &raw(egui::vec2(800.0, 480.0)));
    assert_eq!(shot_callbacks(&out).len(), 1, "the settled capture is issued once");
    let delays = wakes.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    // The deadline is 8 s after admission; the capture was issued ~0.31 s in, so the app must
    // ask for a wake-up close to that timeout, not only for the next paint.
    let deadline_wake = delays.iter().any(|d| d.as_secs_f64() > 7.0 && d.as_secs_f64() <= SCREENSHOT_TIMEOUT_S);
    assert!(deadline_wake, "an issued capture asks the host to wake for its timeout: {delays:?}");
    // The callback never arrives (a hidden window or a display asleep). The host wakes at the
    // requested delay; without this wake-up the timeout below could never be evaluated.
    app.clock_mut().advance(SCREENSHOT_TIMEOUT_S + 1.0);
    hidden_tick(&mut app, &ctx, &frame);
    let value = reply.try_recv().expect("the deadline wake-up produces the timeout reply");
    assert_eq!(value["ok"], false, "{value}");
    assert!(value["error"].as_str().is_some_and(|e| e.contains("no frame")), "{value}");
    assert_eq!(app.shot_bytes, 0);
    assert!(app.pending_screenshots.is_empty());
}

#[test]
fn a_downscaled_capture_is_cropped_with_the_images_own_scale() {
    let ctx = headless();
    let frame = eframe::Frame::_new_kittest();
    let mut app = app_with_comp();
    let geom = ready(&mut app, &ctx, &frame);
    assert_eq!((geom.rect.width(), geom.rect.height(), geom.ppp), (800.0, 480.0, 1.0));
    // The adapter-limit fit (E2) returned half the requested pixels. Left red, right blue.
    let fitted =
        Arc::new(egui::ColorImage::new([400, 240], (0..400 * 240).map(|i| if i % 400 < 200 { egui::Color32::RED } else { egui::Color32::BLUE }).collect()));
    let dir = std::env::temp_dir();
    for (name, crop, want) in [("left", [0.0, 0.0, 400.0, 240.0], egui::Color32::RED), ("right", [400.0, 0.0, 400.0, 240.0], egui::Color32::BLUE)] {
        let path = dir.join(format!("effectcraft-shot-{}-scale-{name}.png", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let reply = screenshot_request(&mut app, &ctx, path.to_str(), ShotTarget::Rect(crop));
        let cb = issue_shot(&mut app, &ctx, &frame);
        cb.complete(Arc::clone(&fitted));
        hidden_tick(&mut app, &ctx, &frame);
        let value = reply.try_recv().expect("the downscaled capture replies");
        assert_eq!(value["ok"], true, "{value}");
        assert_eq!(value["result"]["width"], 200, "{value}");
        assert_eq!(value["result"]["height"], 120, "{value}");
        let png = std::fs::read(&path).expect("the PNG is written");
        let decoded = image::load_from_memory(&png).expect("our PNG decodes").to_rgba8();
        assert_eq!((decoded.width(), decoded.height()), (200, 120), "{value}");
        let px = decoded.get_pixel(100, 60).0;
        assert!(px[0] == want.r() && px[1] == want.g() && px[2] == want.b(), "{name}: {px:?} is not from its half of the fitted image");
        let _ = std::fs::remove_file(&path);
    }
}

#[test]
fn a_capture_before_any_pass_never_uses_the_window_frame_rect() {
    let ctx = headless();
    let frame = eframe::Frame::_new_kittest();
    let mut app = app_with_comp();
    // Only the outer (title bar included) rectangle is known: it is not the captured surface.
    let outer = egui::Rect::from_min_size(egui::pos2(0.0, -30.0), egui::vec2(800.0, 510.0));
    let mut raw = egui::RawInput::default();
    raw.viewports.insert(egui::ViewportId::ROOT, egui::ViewportInfo { outer_rect: Some(outer), ..Default::default() });
    let _ = tick_with(&mut app, &ctx, &frame, &raw);
    let (tx, reply) = std::sync::mpsc::channel();
    app.admit_screenshot(&ctx, None, ShotTarget::Window, tx);
    let value = reply.try_recv().expect("the request is answered now");
    assert_eq!(value["ok"], false, "{value}");
    assert!(value["error"].as_str().is_some_and(|e| e.contains("geometry is not known")), "{value}");
    assert!(app.pending_screenshots.is_empty(), "nothing was reserved against the wrong rectangle");
    assert_eq!(app.shot_bytes, 0);
    assert!(app.want_paint, "the pass that records the geometry is requested");
}

#[test]
fn an_element_that_moves_while_the_ui_settles_is_captured_where_it_is() {
    let ctx = headless();
    let frame = eframe::Frame::_new_kittest();
    let mut app = app_with_comp();
    let geom = ready(&mut app, &ctx, &frame);
    // Any registered panel: the crop follows this element's rectangle.
    let panel = app.auto.previous.iter().chain(app.auto.elements.iter()).find(|e| e.id.starts_with("panel.")).map(|e| e.id.clone());
    let panel = panel.expect("a dock panel is on screen after a completed pass");
    let reply = screenshot_request(&mut app, &ctx, None, ShotTarget::Id(panel.clone()));
    for _ in 0..SCREENSHOT_SETTLE_PASSES {
        let mut raw = raw(egui::vec2(800.0, 480.0));
        pass(&mut app, &ctx, &frame, &mut raw);
    }
    // The panel moves after its last draw: the crop must follow it, not the admission rect.
    let moved = [40.0, 30.0, 300.0, 200.0];
    for list in [&mut app.auto.previous, &mut app.auto.elements] {
        if let Some(e) = list.iter_mut().find(|e| e.id == panel) {
            e.rect = moved;
        }
    }
    app.clock_mut().advance(SCREENSHOT_SETTLE_S + 0.01);
    let out = tick_with(&mut app, &ctx, &frame, &raw(egui::vec2(800.0, 480.0)));
    assert_eq!(shot_callbacks(&out).len(), 1, "the settled capture is issued once");
    let crop = app.pending_screenshots.first().and_then(|s| s.crop).expect("the element crop is resolved at issuance");
    assert!((crop[0] - (moved[0] - geom.rect.min.x)).abs() < 0.01, "{crop:?}");
    assert!((crop[1] - (moved[1] - geom.rect.min.y)).abs() < 0.01, "{crop:?}");
    assert!((crop[2] - moved[2]).abs() < 0.01 && (crop[3] - moved[3]).abs() < 0.01, "{crop:?}");
    // Let it complete and reply, so the request does not outlive the test.
    if let Some(cb) = shot_callbacks(&out).into_iter().next() {
        cb.complete(image(800, 480));
    }
    hidden_tick(&mut app, &ctx, &frame);
    let value = reply.try_recv().expect("the capture replies");
    assert_eq!(value["ok"], true, "{value}");
    assert_eq!((value["result"]["width"].as_u64(), value["result"]["height"].as_u64()), (Some(300), Some(200)), "{value}");
}

// ---------------------------------------------------------------- agents in the open window

/// What an agent may do when its folder is `root`: commands and files that name a `path` only
/// inside it (the desktop app builds the real one from `effectcraft_automation::confine`).
fn agent_scope(root: &std::path::Path) -> Arc<control::AgentScope> {
    let root = root.canonicalize().unwrap();
    let inside = {
        let root = root.clone();
        move |path: &str| if std::path::Path::new(path).starts_with(&root) { Ok(()) } else { Err(format!("cannot write `{path}`: outside the agent folders")) }
    };
    let gate_inside = inside.clone();
    let gate: effectcraft_engine::CommandGate =
        Arc::new(move |_: &mut Session, _: &str, params: &serde_json::Value| params.get("path").and_then(|p| p.as_str()).map_or(Ok(()), &gate_inside));
    Arc::new(control::AgentScope {
        gate,
        check_write: Box::new(inside),
        folders: json!({"write_folder": root}),
        footage: effectcraft_engine::FootageWrap { source: Arc::new(|f| f), recovery: Arc::new(|s| s) },
    })
}

/// Queues an agent's request with `scope`; its reply.
fn send_agent(
    app: &mut EffectcraftApp,
    scope: &Arc<control::AgentScope>,
    method: &str,
    params: serde_json::Value,
) -> std::sync::mpsc::Receiver<serde_json::Value> {
    let (reply_tx, reply) = std::sync::mpsc::channel();
    let (tx, rx) = std::sync::mpsc::channel();
    tx.send(ControlRequest::for_agent(method.into(), params, reply_tx, scope.clone(), None)).unwrap();
    app.control_rx = Some(rx);
    reply
}

#[test]
fn a_project_an_agent_opens_reads_footage_through_its_folders_and_the_persons_next_does_not() {
    let ctx = headless();
    let frame = eframe::Frame::_new_kittest();
    let mut app = app_with_comp();
    let own = app.session.footage.clone();
    let agent_dir = tempfile::tempdir().unwrap();
    let project = agent_dir.path().canonicalize().unwrap().join("agent.ecproj");
    app.session.execute("file.saveAs", json!({"path": project.to_string_lossy()})).unwrap();
    // The agent's footage source stands in for the desktop app's `ConfinedFootage`.
    let confined: Arc<dyn effectcraft_engine::render::FootageSource> = Arc::new(effectcraft_engine::render::NoFootage);
    let wrapped = confined.clone();
    let mut scope = Arc::into_inner(agent_scope(agent_dir.path())).unwrap();
    scope.footage.source = Arc::new(move |_| wrapped.clone());
    let recovery = scope.footage.recovery.clone();
    let scope = Arc::new(scope);
    let open = json!({"command": "file.open", "params": {"path": project.to_string_lossy()}});
    let reply = send_agent(&mut app, &scope, "engine.execute", open.clone());
    hidden_tick(&mut app, &ctx, &frame);
    assert_eq!(reply.try_recv().unwrap()["ok"], true);
    assert!(Arc::ptr_eq(&app.session.footage, &confined), "the agent's project reads footage outside its folders");
    assert!(app.session.agent_footage.is_none(), "the agent's footage wrapper outlived its request");
    assert!(Arc::ptr_eq(app.session.project_recovery.as_ref().unwrap(), &recovery));
    // Reverting it, as the reload after the file changed on disk does, keeps the agent's limits.
    app.session.execute("file.revert", json!({})).unwrap();
    assert!(Arc::ptr_eq(&app.session.footage, &confined), "reloading the agent's project dropped its footage limits");
    assert!(Arc::ptr_eq(app.session.project_recovery.as_ref().unwrap(), &recovery));
    // The person opens a project: its footage is read as before.
    let reply = send(&mut app, "engine.execute", open);
    hidden_tick(&mut app, &ctx, &frame);
    assert_eq!(reply.try_recv().unwrap()["ok"], true);
    assert!(Arc::ptr_eq(&app.session.footage, &own), "the person's project reads footage through the agent's folders");
    assert!(app.session.project_recovery.is_none());
}

#[test]
fn an_agents_request_stays_inside_its_agent_folders() {
    let ctx = headless();
    let frame = eframe::Frame::_new_kittest();
    let mut app = app_with_comp();
    let (agent_dir, other) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let scope = agent_scope(agent_dir.path());
    let save = |path: &std::path::Path| json!({"command": "file.saveAs", "params": {"path": path.to_string_lossy()}});
    let outside = other.path().join("outside.ecproj");
    let reply = send_agent(&mut app, &scope, "engine.execute", save(&outside));
    hidden_tick(&mut app, &ctx, &frame);
    let value = reply.try_recv().unwrap();
    assert_eq!(value["ok"], false, "{value}");
    assert!(!outside.exists(), "the agent saved outside its folder");
    assert!(app.session.command_gate.is_none(), "the gate outlived the agent's request");
    let inside = agent_dir.path().canonicalize().unwrap().join("inside.ecproj");
    let reply = send_agent(&mut app, &scope, "engine.execute", save(&inside));
    hidden_tick(&mut app, &ctx, &frame);
    assert_eq!(reply.try_recv().unwrap()["ok"], true);
    assert!(inside.exists());
    // A screenshot or frame file outside is refused; a frame without one comes back inline.
    let shot = other.path().join("shot.png");
    for method in ["ui.screenshot", "render.frame"] {
        let reply = send_agent(&mut app, &scope, method, json!({"path": shot.to_string_lossy()}));
        hidden_tick(&mut app, &ctx, &frame);
        let value = reply.try_recv().unwrap();
        assert!(value["error"].as_str().is_some_and(|e| e.contains("outside the agent folders")), "{method}: {value}");
    }
    let reply = send_agent(&mut app, &scope, "render.frame", json!({"max_side": 16}));
    hidden_tick(&mut app, &ctx, &frame);
    let value = reply.try_recv().unwrap();
    assert!(value["result"]["png"].is_string() && value["result"].get("path").is_none(), "{value}");
    // The person's own channel isn't confined.
    let reply = send(&mut app, "engine.execute", save(&outside));
    hidden_tick(&mut app, &ctx, &frame);
    assert_eq!(reply.try_recv().unwrap()["ok"], true);
    assert!(outside.exists());
}

#[test]
fn agent_folders_names_the_agents_folders_and_the_persons_channel_is_unrestricted() {
    let ctx = headless();
    let frame = eframe::Frame::_new_kittest();
    let mut app = app_with_comp();
    let agent_dir = tempfile::tempdir().unwrap();
    let reply = send_agent(&mut app, &agent_scope(agent_dir.path()), control::AGENT_FOLDERS_METHOD, json!({}));
    hidden_tick(&mut app, &ctx, &frame);
    let value = reply.try_recv().unwrap();
    assert_eq!(value["result"]["write_folder"].as_str().map(std::path::PathBuf::from), Some(agent_dir.path().canonicalize().unwrap()), "{value}");
    let reply = send(&mut app, control::AGENT_FOLDERS_METHOD, json!({}));
    hidden_tick(&mut app, &ctx, &frame);
    assert_eq!(reply.try_recv().unwrap()["result"]["unrestricted"], true);
}

/// While one agent scope's input waits for a UI pass, a request with other limits waits too, so
/// the input never runs under the other scope's gate.
#[test]
fn a_request_with_other_limits_waits_for_the_input_queued_before_it() {
    let ctx = headless();
    let frame = eframe::Frame::_new_kittest();
    let mut app = app_with_comp();
    ready(&mut app, &ctx, &frame);
    let (dir_a, dir_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b) = (agent_scope(dir_a.path()), agent_scope(dir_b.path()));
    let key = send_agent(&mut app, &a, "ui.key", json!({"key": "Escape"}));
    hidden_tick(&mut app, &ctx, &frame);
    let folders = send_agent(&mut app, &b, control::AGENT_FOLDERS_METHOD, json!({}));
    hidden_tick(&mut app, &ctx, &frame);
    assert!(folders.try_recv().is_err(), "the other scope's request ran before the input was applied");
    assert!(app.session.command_gate.as_ref().is_some_and(|g| Arc::ptr_eq(g, &a.gate)), "the waiting input lost its own gate");
    let mut passes = 0;
    while key.try_recv().is_err() {
        passes += 1;
        assert!(passes < 40, "the key must be applied within a few passes");
        let mut raw = raw(egui::vec2(800.0, 480.0));
        pass(&mut app, &ctx, &frame, &mut raw);
    }
    hidden_tick(&mut app, &ctx, &frame);
    assert_eq!(folders.try_recv().expect("the waiting request runs once the input was applied")["ok"], true);
}

/// An agents link whose launcher switch no longer lets agents in.
fn agents_turned_off(dir: &std::path::Path) -> crate::agents::Agents {
    let mut settings = craft_automation::agents::AgentSettings::default();
    settings.control_port = 0;
    crate::agents::Agents::new(
        Some(dir.to_path_buf()),
        "EffectCraft test".into(),
        craft_automation::agents::AgentSwitch::fixed(true, false),
        settings,
        Box::new(|_| Ok(())),
        Box::new(|_| Err("unused".into())),
    )
}

/// Input an agent queued doesn't apply once the launcher's switch no longer lets agents in: only
/// the agent's events are dropped, its reply says why, and the gate comes off. The person's
/// input queued after it stays, and runs without the agent's gate.
#[test]
fn queued_agent_input_is_dropped_when_agents_are_turned_off() {
    let ctx = headless();
    let frame = eframe::Frame::_new_kittest();
    let mut app = app_with_comp();
    ready(&mut app, &ctx, &frame);
    let dir = tempfile::tempdir().unwrap();
    let key = send_agent(&mut app, &agent_scope(dir.path()), "ui.key", json!({"key": "Escape"}));
    hidden_tick(&mut app, &ctx, &frame);
    assert!(app.agent_input.is_some(), "the agent's key is waiting for a pass");
    let agents_events = app.synthetic.len();
    // The person's key goes after the agent's, and the person's request isn't confined.
    let persons = send(&mut app, "ui.key", json!({"key": "Escape"}));
    hidden_tick(&mut app, &ctx, &frame);
    assert_eq!(app.synthetic.len(), agents_events * 2, "the person's key is queued after the agent's");
    app.agents = Some(agents_turned_off(dir.path()));
    hidden_tick(&mut app, &ctx, &frame);
    let reply = key.try_recv().expect("the waiting reply is answered");
    assert_eq!(reply["ok"], false, "{reply}");
    assert!(app.session.command_gate.is_none() && app.agent_input.is_none(), "the agent's gate outlived its access");
    assert_eq!(app.synthetic.len(), agents_events, "only the agent's input was dropped");
    assert!(persons.try_recv().is_err(), "the person's key is still waiting for its pass");
}

/// A press an applied batch made keeps its release when agents are turned off, so no button
/// stays down; the gate stays until that release has been applied.
#[test]
fn an_applied_press_keeps_its_release_when_agents_are_turned_off() {
    let ctx = headless();
    let frame = eframe::Frame::_new_kittest();
    let mut app = app_with_comp();
    ready(&mut app, &ctx, &frame);
    let dir = tempfile::tempdir().unwrap();
    let _click = send_agent(&mut app, &agent_scope(dir.path()), "ui.click", json!({"x": 40, "y": 40}));
    hidden_tick(&mut app, &ctx, &frame);
    // Hand egui the batches up to and including the press, as passes would.
    let mut pressed = false;
    while !pressed && app.agent_pending > 0 {
        let mut raw = egui::RawInput::default();
        app.feed_synthetic(&mut raw);
        pressed = raw.events.iter().any(|e| matches!(e, egui::Event::PointerButton { pressed: true, .. }));
        app.mark_synthetic_applied();
    }
    assert!(pressed, "the click queued a press");
    app.agents = Some(agents_turned_off(dir.path()));
    hidden_tick(&mut app, &ctx, &frame);
    assert!(app.synthetic.iter().any(|e| matches!(e, egui::Event::PointerButton { pressed: false, .. })), "the release was dropped");
    assert!(app.session.command_gate.is_some(), "the release must still run under the agent's gate");
}

/// Stop after the first drag move, with more movement still queued.
fn drag_in_progress(app: &mut EffectcraftApp, ctx: &egui::Context, frame: &eframe::Frame) -> egui::Pos2 {
    let start = egui::pos2(40.0, 40.0);
    for _ in 0..12 {
        pass(app, ctx, frame, &mut raw(egui::vec2(800.0, 480.0)));
        if let Some(at) = ctx.input(|i| i.pointer.interact_pos().filter(|pos| i.pointer.primary_down() && pos.x > start.x)) {
            assert!(at.x < 240.0);
            return at;
        }
    }
    panic!("the drag never moved with the button down");
}

fn drag_params() -> serde_json::Value {
    json!({"from":{"x":40,"y":40},"to":{"x":240,"y":40},"steps":5})
}

fn queue_floating_paste(ctx: &egui::Context) -> egui::ViewportId {
    let panel = egui::ViewportId::from_hash_of("panel");
    craft_ui::runtime::windows::WindowHost::of(ctx).inject_text(panel, "paste");
    panel
}

fn blur_panel(ctx: &egui::Context, panel: egui::ViewportId) {
    let mut blur = raw(egui::vec2(320.0, 200.0));
    blur.viewport_id = panel;
    blur.viewports.insert(panel, Default::default());
    blur.focused = false;
    blur.events.push(egui::Event::WindowFocused(false));
    ctx.run_ui(blur, |_| {}).textures_delta.clear();
}

#[test]
fn a_floating_paste_cancelled_during_a_root_drag_does_not_discard_queued_input() {
    let ctx = headless();
    let frame = eframe::Frame::_new_kittest();
    let mut app = app_with_comp();
    ready(&mut app, &ctx, &frame);
    let drag = send(&mut app, "ui.drag", drag_params());
    hidden_tick(&mut app, &ctx, &frame);
    let later = send(&mut app, "ui.move", json!({"x":400,"y":40}));
    hidden_tick(&mut app, &ctx, &frame);
    drag_in_progress(&mut app, &ctx, &frame);
    let size = egui::vec2(800.0, 480.0);
    let mut input = raw(size);
    eframe::App::raw_input_hook(&mut app, &ctx, &mut input);
    blur_panel(&ctx, queue_floating_paste(&ctx));
    ctx.run_ui(input, |ui| app.draw(ui, &frame)).textures_delta.clear();
    let mut releases = vec![];
    for _ in 0..24 {
        pass(&mut app, &ctx, &frame, &mut raw(size));
        ctx.input(|i| {
            if i.pointer.primary_released() {
                releases.push(i.pointer.latest_pos());
            }
        });
        if let Ok(reply) = later.try_recv() {
            assert_eq!(drag.try_recv().unwrap()["ok"], true);
            assert_eq!(reply["ok"], true, "{reply}");
            assert_eq!(releases, [Some(egui::pos2(240.0, 40.0))]);
            assert_eq!(ctx.input(|i| i.pointer.latest_pos()), Some(egui::pos2(400.0, 40.0)));
            return;
        }
    }
    panic!("queued move did not finish");
}

#[test]
fn root_blur_repairs_the_move_delivered_while_another_viewport_was_busy() {
    let ctx = headless();
    let frame = eframe::Frame::_new_kittest();
    let mut app = app_with_comp();
    ready(&mut app, &ctx, &frame);
    let drag = send(&mut app, "ui.drag", drag_params());
    hidden_tick(&mut app, &ctx, &frame);
    let previous = drag_in_progress(&mut app, &ctx, &frame);
    let size = egui::vec2(800.0, 480.0);
    let panel = queue_floating_paste(&ctx);
    pass(&mut app, &ctx, &frame, &mut raw(size));
    let delivered = ctx.input(|i| i.pointer.latest_pos().unwrap());
    assert!(delivered.x > previous.x && app.synthetic_in_flight());
    blur_panel(&ctx, panel);
    let mut blur = raw(size);
    blur.focused = false;
    blur.events.push(egui::Event::WindowFocused(false));
    pass(&mut app, &ctx, &frame, &mut blur);
    assert_eq!(drag.try_recv().unwrap()["ok"], false);
    pass(&mut app, &ctx, &frame, &mut raw(size));
    assert!(ctx.input(|i| i.pointer.primary_released() && i.pointer.latest_pos() == Some(delivered)));
}

#[test]
fn a_cancelled_floating_paste_does_not_interrupt_the_next_drag() {
    let ctx = headless();
    let frame = eframe::Frame::_new_kittest();
    let mut app = app_with_comp();
    ready(&mut app, &ctx, &frame);
    blur_panel(&ctx, queue_floating_paste(&ctx));
    let drag = send(&mut app, "ui.drag", drag_params());
    hidden_tick(&mut app, &ctx, &frame);
    for _ in 0..24 {
        pass(&mut app, &ctx, &frame, &mut raw(egui::vec2(800.0, 480.0)));
        if let Ok(reply) = drag.try_recv() {
            assert_eq!(reply["ok"], true, "{reply}");
            assert_eq!(ctx.input(|i| i.pointer.latest_pos()), Some(egui::pos2(240.0, 40.0)));
            return;
        }
    }
    panic!("drag did not finish after a cancelled paste");
}

#[test]
fn withdrawing_an_unapplied_press_clears_the_raw_drag_modifiers() {
    let ctx = headless();
    let frame = eframe::Frame::_new_kittest();
    let mut app = app_with_comp();
    ready(&mut app, &ctx, &frame);
    let mut params = drag_params();
    params["modifiers"] = json!({"shift":true});
    let drag = send(&mut app, "ui.drag", params);
    hidden_tick(&mut app, &ctx, &frame);
    let size = egui::vec2(800.0, 480.0);
    // Only the raw modifier change and the initial move have run.
    for _ in 0..2 {
        pass(&mut app, &ctx, &frame, &mut raw(size));
    }
    assert!(ctx.input(|i| i.modifiers.shift && !i.pointer.primary_down()));
    let mut input = raw(size);
    eframe::App::raw_input_hook(&mut app, &ctx, &mut input);
    craft_ui::runtime::windows::WindowHost::of(&ctx).withdraw_injected(egui::ViewportId::ROOT);
    ctx.run_ui(input, |ui| app.draw(ui, &frame)).textures_delta.clear();
    assert_eq!(drag.try_recv().unwrap()["ok"], false);
    pass(&mut app, &ctx, &frame, &mut raw(size));
    assert!(ctx.input(|i| i.modifiers.is_none() && !i.pointer.primary_down()));
}

#[test]
fn revoking_a_drag_before_the_press_resets_modifiers_before_personal_input() {
    for prepared in [false, true] {
        let ctx = headless();
        let frame = eframe::Frame::_new_kittest();
        let mut app = app_with_comp();
        ready(&mut app, &ctx, &frame);
        let dir = tempfile::tempdir().unwrap();
        let mut params = drag_params();
        params["modifiers"] = json!({"shift":true});
        let drag = send_agent(&mut app, &agent_scope(dir.path()), "ui.drag", params);
        hidden_tick(&mut app, &ctx, &frame);
        let size = egui::vec2(800.0, 480.0);
        for _ in 0..2 {
            pass(&mut app, &ctx, &frame, &mut raw(size));
        }
        assert!(ctx.input(|i| i.modifiers.shift && !i.pointer.primary_down()));
        let mut input = raw(size);
        if prepared {
            eframe::App::raw_input_hook(&mut app, &ctx, &mut input);
        }
        app.agents = Some(agents_turned_off(dir.path()));
        hidden_tick(&mut app, &ctx, &frame);
        assert_eq!(drag.try_recv().unwrap()["ok"], false);
        if prepared {
            ctx.run_ui(input, |ui| app.draw(ui, &frame)).textures_delta.clear();
        }
        app.synthetic.push(egui::Event::Copy);
        pass(&mut app, &ctx, &frame, &mut raw(size));
        assert!(ctx.input(|i| i.events.contains(&egui::Event::Copy) && i.modifiers.is_none() && !i.pointer.primary_down()), "prepared={prepared}");
        assert!(app.session.command_gate.is_none());
    }
}

#[test]
fn control_drag_preserves_ctrl_on_non_mac_platforms() {
    let ctx = headless();
    let frame = eframe::Frame::_new_kittest();
    let mut app = app_with_comp();
    ready(&mut app, &ctx, &frame);
    ctx.set_os(egui::os::OperatingSystem::Nix);
    let mut params = drag_params();
    params["modifiers"] = json!({"ctrl":true});
    let drag = send(&mut app, "ui.drag", params);
    hidden_tick(&mut app, &ctx, &frame);
    let mut buttons = vec![];
    for _ in 0..24 {
        pass(&mut app, &ctx, &frame, &mut raw(egui::vec2(800.0, 480.0)));
        ctx.input(|i| {
            for event in &i.events {
                if let egui::Event::PointerButton { pressed, modifiers, .. } = event {
                    buttons.push((*pressed, modifiers.ctrl, modifiers.command));
                }
            }
        });
        if let Ok(reply) = drag.try_recv() {
            assert_eq!(reply["ok"], true);
            assert_eq!(buttons, [(true, true, true), (false, true, true)]);
            return;
        }
    }
    panic!("Control drag did not finish");
}

#[test]
fn focus_loss_only_interrupts_a_shift_drag_before_its_release_runs() {
    for released in [true, false] {
        let ctx = headless();
        let frame = eframe::Frame::_new_kittest();
        let mut app = app_with_comp();
        ready(&mut app, &ctx, &frame);
        let mut params = drag_params();
        params["modifiers"] = json!({"shift":true});
        let drag = send(&mut app, "ui.drag", params);
        hidden_tick(&mut app, &ctx, &frame);
        let later = send(&mut app, "ui.move", json!({"x":400,"y":40}));
        hidden_tick(&mut app, &ctx, &frame);
        let size = egui::vec2(800.0, 480.0);
        for _ in 0..24 {
            pass(&mut app, &ctx, &frame, &mut raw(size));
            if matches!(app.synthetic.first(), Some(egui::Event::PointerButton { pressed: false, .. })) {
                break;
            }
        }
        assert!(matches!(app.synthetic.first(), Some(egui::Event::PointerButton { pressed: false, .. })));
        if released {
            pass(&mut app, &ctx, &frame, &mut raw(size));
            assert!(ctx.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::PointerButton { pressed: false, modifiers, .. } if modifiers.shift))));
        }
        assert!(drag.try_recv().is_err() && later.try_recv().is_err());
        // Model a completed request still awaiting a non-discarded pass.
        let (reply, completed) = std::sync::mpsc::channel();
        app.input_waiters.insert(0, InputWaiter { event_count: 1, remaining: 0, reply });
        let mut blur = raw(size);
        blur.focused = false;
        blur.events.push(egui::Event::WindowFocused(false));
        pass(&mut app, &ctx, &frame, &mut blur);
        assert_eq!(completed.try_recv().expect("a repair release must not delay a completed reply")["ok"], true);
        for _ in 0..8 {
            pass(&mut app, &ctx, &frame, &mut raw(size));
            if app.synthetic.is_empty() && !app.synthetic_in_flight() {
                break;
            }
        }
        assert_eq!(drag.try_recv().unwrap()["ok"], released);
        assert_eq!(later.try_recv().unwrap()["ok"], released);
        assert!(!ctx.input(|i| i.pointer.primary_down()));
        if released {
            assert_eq!(ctx.input(|i| i.pointer.latest_pos()), Some(egui::pos2(400.0, 40.0)));
        }
    }
}

#[test]
fn focus_loss_releases_the_applied_drag_under_its_gate() {
    let ctx = headless();
    let frame = eframe::Frame::_new_kittest();
    let mut app = app_with_comp();
    ready(&mut app, &ctx, &frame);
    let dir = tempfile::tempdir().unwrap();
    let drag = send_agent(&mut app, &agent_scope(dir.path()), "ui.drag", drag_params());
    hidden_tick(&mut app, &ctx, &frame);
    let at = drag_in_progress(&mut app, &ctx, &frame);
    let mut releases = vec![];
    for step in 0..8 {
        assert!(app.session.command_gate.is_some());
        let mut input = raw(egui::vec2(800.0, 480.0));
        input.focused = false;
        if step == 0 {
            input.events.push(egui::Event::WindowFocused(false));
        }
        pass(&mut app, &ctx, &frame, &mut input);
        ctx.input(|i| {
            for event in &i.events {
                if let egui::Event::PointerButton { button: egui::PointerButton::Primary, pressed: false, pos, .. } = event {
                    releases.push(*pos);
                }
            }
        });
        if app.session.command_gate.is_none() {
            break;
        }
    }
    assert_eq!(drag.try_recv().unwrap()["ok"], false);
    assert_eq!(releases, [at]);
    assert!(!ctx.input(|i| i.pointer.primary_down()));
    assert!(app.session.command_gate.is_none() && app.synthetic.is_empty());
}

#[test]
fn a_later_drag_interruption_does_not_fail_a_completed_click() {
    let ctx = headless();
    let frame = eframe::Frame::_new_kittest();
    let mut app = app_with_comp();
    ready(&mut app, &ctx, &frame);
    let first = send(&mut app, "ui.click", json!({"x":20,"y":40}));
    hidden_tick(&mut app, &ctx, &frame);
    let drag = send(&mut app, "ui.drag", drag_params());
    hidden_tick(&mut app, &ctx, &frame);
    app.synthetic.push(egui::Event::Copy);
    let later = send(&mut app, "ui.click", json!({"x":320,"y":40}));
    hidden_tick(&mut app, &ctx, &frame);
    app.synthetic.push(egui::Event::Paste("after".into()));
    drag_in_progress(&mut app, &ctx, &frame);
    assert_eq!(first.try_recv().expect("the click already finished")["ok"], true);
    assert!(drag.try_recv().is_err() && later.try_recv().is_err());
    let mut input = raw(egui::vec2(800.0, 480.0));
    eframe::App::raw_input_hook(&mut app, &ctx, &mut input);
    craft_ui::runtime::windows::WindowHost::of(&ctx).withdraw_injected(egui::ViewportId::ROOT);
    ctx.run_ui(input, |ui| app.draw(ui, &frame)).textures_delta.clear();
    let interrupted = drag.try_recv().unwrap();
    let discarded = later.try_recv().unwrap();
    assert_eq!(interrupted["ok"], false);
    assert_eq!(discarded["ok"], false);
    assert_ne!(interrupted["error"], discarded["error"]);
    assert_eq!(app.synthetic, [egui::Event::Copy, egui::Event::Paste("after".into())]);
}

#[test]
fn withdrawn_drag_discards_every_failed_request_but_keeps_the_persons_input() {
    let ctx = headless();
    let frame = eframe::Frame::_new_kittest();
    let mut app = app_with_comp();
    ready(&mut app, &ctx, &frame);
    let dir = tempfile::tempdir().unwrap();
    let scope = agent_scope(dir.path());
    let drag = send_agent(&mut app, &scope, "ui.drag", drag_params());
    hidden_tick(&mut app, &ctx, &frame);
    let later = send_agent(&mut app, &scope, "ui.click", json!({"x":320,"y":40}));
    hidden_tick(&mut app, &ctx, &frame);
    let person = send(&mut app, "ui.move", json!({"x":400,"y":40}));
    hidden_tick(&mut app, &ctx, &frame);
    drag_in_progress(&mut app, &ctx, &frame);
    let mut input = raw(egui::vec2(800.0, 480.0));
    eframe::App::raw_input_hook(&mut app, &ctx, &mut input);
    craft_ui::runtime::windows::WindowHost::of(&ctx).withdraw_injected(egui::ViewportId::ROOT);
    ctx.run_ui(input, |ui| app.draw(ui, &frame)).textures_delta.clear();
    assert_eq!(drag.try_recv().unwrap()["ok"], false);
    assert_eq!(later.try_recv().unwrap()["ok"], false);
    assert!(person.try_recv().is_err());
    for _ in 0..16 {
        pass(&mut app, &ctx, &frame, &mut raw(egui::vec2(800.0, 480.0)));
        assert!(!ctx.input(|i| i.pointer.primary_pressed()), "the failed click ran");
        if let Ok(reply) = person.try_recv() {
            assert_eq!(reply["ok"], true);
            assert_eq!(ctx.input(|i| i.pointer.latest_pos()), Some(egui::pos2(400.0, 40.0)));
            assert!(app.session.command_gate.is_none());
            return;
        }
    }
    panic!("the person's move did not finish");
}

#[test]
fn revoked_drag_releases_at_the_last_applied_point_under_the_gate() {
    for prepared in [false, true] {
        let ctx = headless();
        let frame = eframe::Frame::_new_kittest();
        let mut app = app_with_comp();
        ready(&mut app, &ctx, &frame);
        let dir = tempfile::tempdir().unwrap();
        let drag = send_agent(&mut app, &agent_scope(dir.path()), "ui.drag", drag_params());
        hidden_tick(&mut app, &ctx, &frame);
        let at = drag_in_progress(&mut app, &ctx, &frame);
        let mut input = raw(egui::vec2(800.0, 480.0));
        if prepared {
            eframe::App::raw_input_hook(&mut app, &ctx, &mut input);
        }
        app.agents = Some(agents_turned_off(dir.path()));
        hidden_tick(&mut app, &ctx, &frame);
        assert_eq!(drag.try_recv().unwrap()["ok"], false);
        let mut releases = vec![];
        for step in 0..8 {
            assert!(app.session.command_gate.is_some(), "the release lost its gate");
            if step == 0 && prepared {
                ctx.run_ui(input.take(), |ui| app.draw(ui, &frame)).textures_delta.clear();
            } else {
                pass(&mut app, &ctx, &frame, &mut raw(egui::vec2(800.0, 480.0)));
            }
            ctx.input(|i| {
                for event in &i.events {
                    match event {
                        egui::Event::PointerMoved(pos) => assert_eq!(*pos, at, "revoked motion ran"),
                        egui::Event::PointerButton { pos, pressed: false, .. } => releases.push(*pos),
                        _ => {}
                    }
                }
            });
            if app.session.command_gate.is_none() {
                break;
            }
        }
        assert_eq!(releases, [at]);
        assert!(!ctx.input(|i| i.pointer.primary_down()));
        assert!(app.session.command_gate.is_none() && app.synthetic.is_empty());
    }
}

#[test]
fn input_an_agent_queues_runs_behind_its_gate_until_a_pass_applied_it() {
    let ctx = headless();
    let frame = eframe::Frame::_new_kittest();
    let mut app = app_with_comp();
    ready(&mut app, &ctx, &frame);
    let agent_dir = tempfile::tempdir().unwrap();
    let reply = send_agent(&mut app, &agent_scope(agent_dir.path()), "ui.key", json!({"key": "Escape"}));
    hidden_tick(&mut app, &ctx, &frame);
    assert!(app.session.command_gate.is_some(), "the commands the agent's key runs must stay inside its folders");
    let mut passes = 0;
    while reply.try_recv().is_err() {
        passes += 1;
        assert!(passes < 40, "the key must be applied within a few passes");
        let mut raw = raw(egui::vec2(800.0, 480.0));
        pass(&mut app, &ctx, &frame, &mut raw);
    }
    assert!(app.session.command_gate.is_none(), "after the agent's input, what runs is the person's again");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn agents_cannot_change_the_agent_settings() {
    let ctx = headless();
    let mut app = app_with_comp();
    let agent_dir = tempfile::tempdir().unwrap();
    app.session.command_gate = Some(agent_scope(agent_dir.path()).gate.clone());
    let e = crate::menus::invoke(&mut app, &ctx, crate::agents::SETTINGS_COMMAND, json!({"writeRoot": "/"})).unwrap_err();
    assert!(e.contains("Agents can't change the agent settings"), "{e}");
}

#[test]
fn an_agents_request_past_its_deadline_or_with_odd_params_does_not_run() {
    let ctx = headless();
    let frame = eframe::Frame::_new_kittest();
    let mut app = app_with_comp();
    let agent_dir = tempfile::tempdir().unwrap();
    let scope = agent_scope(agent_dir.path());
    // The agents channel stopped waiting: the request is skipped, not run late.
    let (reply_tx, reply) = std::sync::mpsc::channel();
    let past = craft_ui::runtime::motion::now().checked_sub(std::time::Duration::from_secs(1));
    let request = ControlRequest::for_agent("engine.execute".into(), json!({"command": "comp.new", "params": {"name": "Late"}}), reply_tx, scope.clone(), past);
    let (tx, rx) = std::sync::mpsc::channel();
    tx.send(request).unwrap();
    app.control_rx = Some(rx);
    hidden_tick(&mut app, &ctx, &frame);
    assert!(reply.try_recv().is_err() && !has_comp(&app, "Late"), "a request nobody waits for ran");
    // `null` params are `{}`: a frame comes back inline; other non-objects are refused.
    let reply = send_agent(&mut app, &scope, "render.frame", serde_json::Value::Null);
    hidden_tick(&mut app, &ctx, &frame);
    let value = reply.try_recv().unwrap();
    assert!(value["result"]["png"].is_string() && value["result"].get("path").is_none(), "{value}");
    let reply = send_agent(&mut app, &scope, "render.frame", json!([]));
    hidden_tick(&mut app, &ctx, &frame);
    assert_eq!(reply.try_recv().unwrap()["ok"], false);
}

#[test]
fn the_persons_channel_is_not_confined_while_an_agents_input_waits() {
    let ctx = headless();
    let frame = eframe::Frame::_new_kittest();
    let mut app = app_with_comp();
    ready(&mut app, &ctx, &frame);
    let (agent_dir, other) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let _ = send_agent(&mut app, &agent_scope(agent_dir.path()), "ui.key", json!({"key": "Escape"}));
    hidden_tick(&mut app, &ctx, &frame);
    assert!(app.session.command_gate.is_some(), "the agent's input is pending");
    let outside = other.path().join("person.ecproj");
    let reply = send(&mut app, "engine.execute", json!({"command": "file.saveAs", "params": {"path": outside.to_string_lossy()}}));
    hidden_tick(&mut app, &ctx, &frame);
    assert_eq!(reply.try_recv().unwrap()["ok"], true);
    assert!(outside.exists());
    assert!(app.session.command_gate.is_some(), "the agent's pending input keeps its gate");
}
