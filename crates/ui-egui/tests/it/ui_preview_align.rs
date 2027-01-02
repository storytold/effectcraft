//! Headless checks for M13.8: the Preview panel's per-shortcut options drive playback (range,
//! play from, resolution, overlays, full screen, move time), the preview shortcuts pick their
//! options, and the Align panel runs `layer.align` / `layer.distribute`.

use effectcraft_engine::Session;
use effectcraft_engine::preview::PreviewShortcut;
use effectcraft_engine::project::LayerId;
use effectcraft_engine::time::Tick;
use effectcraft_ui_egui::EffectcraftApp;
use effectcraft_ui_egui::dock::PanelKind;
use effectcraft_ui_egui::state::Tool;
use egui::{Event, Pos2, pos2};
use egui_kittest::Harness;
use serde_json::json;

fn harness() -> Harness<'static, EffectcraftApp> {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Preview", "width": 320, "height": 180, "frameRate": 24, "duration": 10})).unwrap();
    s.execute("layer.newSolid", json!({"name": "A", "color": "#406080", "width": 40, "height": 30})).unwrap();
    s.execute("layer.newSolid", json!({"name": "B", "color": "#806040", "width": 60, "height": 20})).unwrap();
    let mut h = Harness::builder()
        .with_size(egui::vec2(1600.0, 1000.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(s));
    h.run_steps(3);
    h
}

fn invoke(h: &mut Harness<'_, EffectcraftApp>, id: &str, p: serde_json::Value) -> serde_json::Value {
    let ctx = h.ctx.clone();
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, id, p).unwrap()
}

fn click(h: &mut Harness<'_, EffectcraftApp>, id: &str) {
    let e = h.state().auto.find(id).unwrap_or_else(|| panic!("no {id}")).clone();
    let p: Pos2 = pos2(e.rect[0] + e.rect[2] / 2.0, e.rect[1] + e.rect[3] / 2.0);
    h.input_mut().events.push(Event::PointerMoved(p));
    h.input_mut().events.push(Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() });
    h.step();
    h.input_mut().events.push(Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed: false, modifiers: Default::default() });
    h.run_steps(2);
}

fn set(h: &mut Harness<'_, EffectcraftApp>, p: serde_json::Value) {
    h.state_mut().session.execute("playback.settings.set", p).unwrap();
}

#[test]
fn preview_panel_edits_the_shown_shortcut() {
    let mut h = harness();
    invoke(&mut h, "window.panel", json!({"panel": "preview"}));
    h.state_mut().toggle_maximize(PanelKind::Preview);
    h.run_steps(3);
    click(&mut h, "preview.shortcut");
    click(&mut h, "preview.shortcut.3");
    assert_eq!(h.state().session.prefs.preview.current, PreviewShortcut::ShiftNumpad0);
    click(&mut h, "preview.fullScreen");
    assert!(h.state().session.prefs.preview.shift_numpad0.full_screen);
    assert!(!h.state().session.prefs.preview.spacebar.full_screen);
    click(&mut h, "preview.range");
    click(&mut h, "preview.range.3");
    h.run_steps(2);
    assert!(h.state().auto.find("preview.preRoll").is_some());
}

#[test]
fn playback_follows_the_shortcut_options() {
    let mut h = harness();
    h.state_mut().session.execute("comp.workArea", json!({"start": 2.0, "end": 4.0})).unwrap();
    set(&mut h, json!({"shortcut": "numpad0", "moveTimeToPreviewTime": false, "resolution": "quarter", "includeOverlays": false}));
    h.state_mut().session.set_time(Tick::from_seconds_f64(7.0));
    invoke(&mut h, "playback.ramPreview", json!({}));
    let app = h.state();
    assert!(app.playback.playing);
    assert_eq!(app.playback.shortcut, PreviewShortcut::Numpad0);
    let pl = app.playback.plan.unwrap();
    assert_eq!((pl.start, pl.end, pl.first), (48, 95, 48));
    assert_eq!(app.session.time(), Tick::from_seconds_f64(2.0));
    assert!(!app.overlays_visible());
    invoke(&mut h, "playback.stop", json!({}));
    assert!(!h.state().playback.playing);
    assert_eq!(h.state().session.time(), Tick::from_seconds_f64(7.0));
    assert!(h.state().overlays_visible());

    set(&mut h, json!({"shortcut": "spacebar", "fullScreen": true, "skip": 2}));
    invoke(&mut h, "playback.toggle", json!({}));
    assert_eq!(h.state().ui.maximized, Some(PanelKind::Composition));
    assert_eq!(h.state().playback.plan.unwrap().step, 3);
    invoke(&mut h, "playback.toggle", json!({}));
    assert_eq!(h.state().ui.maximized, None);

    let ev = Event::Key { key: egui::Key::Space, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::SHIFT };
    h.input_mut().events.push(ev);
    h.step();
    assert!(h.state().playback.playing);
    assert_eq!(h.state().playback.shortcut, PreviewShortcut::ShiftSpacebar);
}

#[test]
fn a_preview_shows_every_layer_control_or_none() {
    let (mut app, plate, camera) = crate::ui_camera_tracker::app();
    let s = &mut app.session;
    let mut run = |id: &str, p: serde_json::Value, made: &str| s.execute(id, p).unwrap().pointer(made).unwrap().as_u64().unwrap();
    run("track.motion", json!({"layer": plate}), "/tracker");
    let point = run("effect.apply", json!({"layer": plate, "effect": "ec.control.point"}), "/effects/0");
    let mesh = run("effect.apply", json!({"layer": plate, "effect": "ec.distort.meshwarp"}), "/effects/0");
    let shape = run("layer.newShape", json!({"kind": "rect"}), "/layer");
    let gradient = run("layer.addShapeItem", json!({"layer": shape, "kind": "gfill"}), "/uid");
    let text = run("layer.newText", json!({"text": "abc"}), "/layer");
    let animator = run("layer.addTextAnimator", json!({"layer": text, "property": "fillColor"}), "/animator");
    run("puppet.addPin", json!({"layer": plate, "position": [320, 180]}), "/pin");
    run("layer.newLight", json!({"kind": "Point", "position": [320, 180, -200]}), "/layer");
    let selected = [(plate, camera), (plate, point), (plate, mesh), (shape, gradient), (text, animator)].map(|(l, p)| (LayerId(l), p));
    s.state.selected_layers = vec![LayerId(plate), LayerId(shape), LayerId(text)];
    s.state.selected_props = selected.to_vec();
    let mut h =
        Harness::builder().with_size(egui::vec2(1600.0, 1000.0)).with_context_setup(effectcraft_ui_egui::framework::install_headless).build_eframe(|_| app);
    let with_selection = ["handle", "track", "cameraTracker", "effectPoint", "meshWarp", "gradientPoint", "textRange", "light"];
    for (tool, kinds) in [(Tool::Selection, &with_selection[..]), (Tool::PuppetBend, &["puppetPin", "light"])] {
        h.state_mut().ui.tool = tool;
        h.run_steps(3);
        let shown = |h: &Harness<'_, EffectcraftApp>| -> Vec<&str> {
            let is_shown = |k: &&str| h.state().auto.elements.iter().any(|e| e.id.starts_with(&format!("viewer.{k}.")));
            kinds.iter().copied().filter(is_shown).collect()
        };
        assert_eq!(shown(&h), kinds, "before the preview");
        for include in [false, true] {
            set(&mut h, json!({"includeLayerControls": include}));
            invoke(&mut h, "playback.toggle", json!({}));
            h.step();
            assert_eq!(shown(&h), if include { kinds } else { &[] }, "Layer Controls {include}");
            invoke(&mut h, "playback.stop", json!({}));
        }
    }
}

#[test]
fn cache_before_playback_waits_then_plays_cached() {
    let mut h = harness();
    set(&mut h, json!({"shortcut": "spacebar", "cacheBeforePlayback": true, "range": "entireDuration", "playFrom": "rangeStart"}));
    invoke(&mut h, "playback.toggle", json!({}));
    assert!(h.state().playback.caching);
    // Pressing again while caching ("If caching, play cached frames") stops only when nothing
    // is cached yet, otherwise plays the cached frames.
    h.run_steps(4);
    invoke(&mut h, "playback.toggle", json!({}));
    let st = &h.state().playback;
    assert!(!st.caching);
    if st.playing {
        let pl = st.plan.unwrap();
        assert!(pl.end < 239);
    }
}

#[test]
fn align_panel_runs_align_and_distribute() {
    let mut h = harness();
    invoke(&mut h, "window.panel", json!({"panel": "align"}));
    h.state_mut().toggle_maximize(PanelKind::Align);
    h.run_steps(3);
    let ids: Vec<u64> = h.state().session.active_comp().unwrap().layers.iter().map(|l| l.id.0).collect();
    h.state_mut().session.execute("layer.select", json!({"layers": ids})).unwrap();
    h.run_steps(2);
    let pos = |h: &Harness<'_, EffectcraftApp>| -> Vec<(f64, f64)> {
        let c = h.state().session.active_comp().unwrap();
        ["A", "B"]
            .iter()
            .map(|n| {
                let l = c.layers.iter().find(|l| l.name == *n).unwrap();
                let x = l.transform().unwrap().get("position").unwrap().value_at(Tick::ZERO).to_json()[0].as_f64().unwrap();
                (x, if *n == "A" { 40.0 } else { 60.0 })
            })
            .collect()
    };
    let orig = pos(&h);
    click(&mut h, "align.left");
    assert_eq!(pos(&h), vec![(20.0, 40.0), (30.0, 60.0)]);
    h.state_mut().session.execute("edit.undo", json!({})).unwrap();
    assert_eq!(pos(&h), orig);
    click(&mut h, "align.to");
    click(&mut h, "align.to");
    h.state_mut().ui.align_to_selection = true;
    h.run_steps(2);
    click(&mut h, "align.right");
    let p = pos(&h);
    let right = |(x, w): (f64, f64)| x + w / 2.0;
    let goal = orig.iter().map(|v| right(*v)).fold(f64::NEG_INFINITY, f64::max);
    assert!((right(p[0]) - goal).abs() < 1e-9 && (right(p[1]) - goal).abs() < 1e-9, "{p:?}");
    click(&mut h, "distribute.hcenter");
    assert_eq!(pos(&h), p);
}

#[test]
fn cache_before_playback_plays_what_fits_in_ram() {
    let mut h = harness();
    set(&mut h, json!({"shortcut": "spacebar", "cacheBeforePlayback": true, "range": "entireDuration", "playFrom": "rangeStart"}));
    h.run_steps(2);
    // Room for about 12 full-size frames: the 240-frame range can't all be cached.
    h.state().frames.set_budget(320 * 180 * 4 * 12);
    invoke(&mut h, "playback.toggle", json!({}));
    assert!(h.state().playback.caching);
    for _ in 0..600 {
        h.step();
        if !h.state().playback.caching {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let st = &h.state().playback;
    assert!(st.playing && !st.caching, "caching finished and the preview plays");
    let pl = st.plan.unwrap();
    assert!(pl.start == 0 && pl.end < 239 && pl.end >= 9, "cut to what fits: {}..{}", pl.start, pl.end);
}

#[test]
fn auto_resolution_is_the_same_playing_and_paused() {
    let mut h = harness();
    let paused = h.state().viewer_scale(0.5, 2.0);
    h.state_mut().playback.playing = true;
    assert_eq!(h.state().viewer_scale(0.5, 2.0), paused);
}

#[test]
fn achieved_frame_rate_and_real_time() {
    let mut p = effectcraft_ui_egui::Playback { playing: true, fps: 24.0, ..Default::default() };
    assert_eq!(p.achieved_fps(), None);
    for i in 0..25 {
        p.frame_shown(i as f64 / 24.0);
    }
    assert!((p.achieved_fps().unwrap() - 24.0).abs() < 1e-9);
    assert_eq!(p.real_time(), Some(true));
    let mut slow = effectcraft_ui_egui::Playback { playing: true, fps: 24.0, ..Default::default() };
    for i in 0..13 {
        slow.frame_shown(i as f64 / 12.0);
    }
    assert_eq!(slow.real_time(), Some(false));
    assert_eq!(slow.shown_at.len(), 13, "only the last second counts");
}

#[test]
fn cache_frames_when_idle_fills_the_work_area() {
    let mut h = harness();
    let cid = h.state().session.active_comp_id().unwrap();
    let cached = |h: &Harness<'_, EffectcraftApp>| h.state().frames.cached_frames(&h.state().shown_series(cid)).len();
    // Off (it is on by default): only a few frames ahead of the current time are prefetched (the
    // work area is the whole 240 frames).
    invoke(&mut h, "playback.cacheWhenIdle", json!({"value": false}));
    for _ in 0..120 {
        h.step();
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    let before = cached(&h);
    assert!(before < 240, "{before}");
    invoke(&mut h, "playback.cacheWhenIdle", json!({"value": true}));
    let mut n = 0;
    for _ in 0..4000 {
        h.step();
        n = cached(&h);
        if n >= 240 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    assert_eq!(n, 240, "the work area is cached while idle");
}

/// A preview that plays into frames it already cached (after a loop) keeps rendering the next
/// uncached ones: the prefetch window used to end within the cached run, and the workers stood
/// idle until the playhead came near its end.
#[test]
fn playback_prefetches_past_the_cached_frames_ahead() {
    let mut h = harness();
    let cid = h.state().session.active_comp_id().unwrap();
    let series = h.state().shown_series(cid);
    let scale = series.scale as f64 / 1000.0;
    // Off, or a setup slower than its one idle second (coverage) caches frames past 120 too.
    invoke(&mut h, "playback.cacheWhenIdle", json!({"value": false}));
    // The first 120 frames (5 s) are cached: more than the widest old window (16 workers × 6).
    for f in 0..120 {
        h.state().request_frame(cid, f, scale);
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while std::time::Instant::now() < deadline {
        if h.state().frames.cached_frames(&series).len() >= 120 && h.state().frames.inflight() == 0 {
            break;
        }
        h.step();
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    let cached = h.state().frames.cached_frames(&series);
    assert_eq!(cached, (0..120).collect::<Vec<_>>(), "setup cached {} frames before playback: {cached:?}", cached.len());
    // Rendering/instrumentation time must not move the playhead near the end of the
    // cached run. Exercise real prefetch workers while holding playback in its first second.
    h.state_mut().use_manual_clock();
    h.state_mut().session.set_time(Tick::ZERO);
    invoke(&mut h, "playback.toggle", json!({}));
    // The first pass sees the frames ahead cached and starts the clock (a silent preview holds
    // its first frame until a few are, as one with sound does).
    h.step();
    h.state_mut().clock_mut().advance(0.25);
    h.run_steps(2);
    assert!(h.state().playback.playing);
    let cur = h.state().session.time();
    assert!(cur > Tick::ZERO, "playback advances with the manual clock");
    assert!(cur < Tick::from_seconds_f64(1.0), "{cur:?}");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while std::time::Instant::now() < deadline {
        if h.state().frames.cached_frames(&series).iter().any(|&f| f >= 120) {
            break;
        }
        h.step();
        std::thread::sleep(std::time::Duration::from_millis(1));
        assert_eq!(h.state().session.time(), cur, "worker waits do not advance playback");
    }
    assert!(h.state().frames.cached_frames(&series).iter().any(|&f| f >= 120), "frames past the cached run render while it plays the first second");
}

#[test]
fn cache_frames_when_idle_survives_an_inverted_work_area() {
    let mut h = harness();
    // Start set past the end: an empty work area (it panicked in `clamp` / `rem_euclid`).
    invoke(&mut h, "comp.workArea", json!({"end": 2.0}));
    invoke(&mut h, "comp.workArea", json!({"start": 5.0}));
    invoke(&mut h, "playback.cacheWhenIdle", json!({"value": true}));
    for _ in 0..150 {
        h.step();
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    assert!(!h.state().playback.playing);
}

/// A preview that played at full rate and then stalls on frames that aren't cached still steps
/// down: the rate from before the stall doesn't count once nothing was shown for a second. (The
/// last second shown kept reading as full rate through the stall, and it never stepped down.)
#[test]
fn playback_that_stalls_after_keeping_up_steps_down() {
    let mut h = harness();
    h.state_mut().session.prefs.previews.adaptive_playback = true;
    h.state().frames.set_budget(0);
    h.state_mut().use_manual_clock();
    invoke(&mut h, "playback.toggle", json!({}));
    h.step();
    assert!(h.state().playback.playing);
    // A second shown at the comp's rate, just before the stall.
    let t0 = h.state().now();
    for i in 0..30 {
        h.state_mut().playback.frame_shown(t0 - 1.0 + f64::from(i) / 30.0);
    }
    for _ in 0..25 {
        h.state_mut().clock_mut().advance(0.1);
        h.step();
    }
    assert_eq!(h.state().viewer_scale(1.0, 1.0), 0.5);
}

#[test]
fn playback_that_cannot_keep_up_steps_down_a_resolution() {
    let stall = |h: &mut Harness<'_, EffectcraftApp>, secs: f64| {
        for _ in 0..(secs / 0.1).round() as usize {
            h.state_mut().clock_mut().advance(0.1);
            h.step();
        }
    };
    let play = |h: &mut Harness<'_, EffectcraftApp>| {
        h.state_mut().use_manual_clock();
        invoke(h, "playback.toggle", json!({}));
        h.step();
        assert!(h.state().playback.playing);
    };
    let mut h = harness();
    assert!(h.state().session.prefs.previews.adaptive_playback);
    h.state().frames.set_budget(0);
    play(&mut h);
    stall(&mut h, 1.5);
    assert_eq!(h.state().viewer_scale(1.0, 1.0), 1.0, "it waits two seconds before it steps down");
    stall(&mut h, 0.7);
    assert_eq!(h.state().viewer_scale(1.0, 1.0), 0.5);
    stall(&mut h, 1.5);
    assert_eq!(h.state().viewer_scale(1.0, 1.0), 0.5, "and two more before the next step");
    stall(&mut h, 0.7);
    assert_eq!(h.state().viewer_scale(1.0, 1.0), 0.25);
    invoke(&mut h, "playback.toggle", json!({}));
    assert!(!h.state().playback.playing);
    assert_eq!(h.state().viewer_scale(1.0, 1.0), 1.0, "stopped: the viewer's resolution again");

    let cid = h.state().session.active_comp_id().unwrap();
    std::sync::Arc::make_mut(&mut h.state_mut().session.project).comp_mut(cid).unwrap().resolution = effectcraft_engine::project::Resolution::Full;
    play(&mut h);
    stall(&mut h, 2.5);
    assert_eq!(h.state().viewer_scale(1.0, 1.0), 1.0);
    invoke(&mut h, "playback.toggle", json!({}));

    std::sync::Arc::make_mut(&mut h.state_mut().session.project).comp_mut(cid).unwrap().resolution = effectcraft_engine::project::Resolution::Auto;
    h.state_mut().session.prefs.previews.adaptive_playback = false;
    play(&mut h);
    stall(&mut h, 2.5);
    assert_eq!(h.state().viewer_scale(1.0, 1.0), 1.0);
}

/// A preview that renders every frame at once plays in real time even when the RAM preview holds
/// only a few frames. (The pace measured its lead over twice the prefetch depth, more frames than
/// a small RAM preview keeps ahead, so such a preview was slowed to a fraction of its frame rate.)
#[test]
fn a_preview_that_keeps_up_plays_in_real_time_with_a_small_ram_preview() {
    let mut h = harness();
    let cid = h.state().session.active_comp_id().unwrap();
    let series = h.state().shown_series(cid);
    let s = series.scale as f64 / 1000.0;
    let frame = (320.0 * s).ceil() * (180.0 * s).ceil() * 4.0;
    // Room for 4 frames (90 % of 5): the prefetch keeps the current frame and 2 after it.
    h.state().frames.set_budget((frame * 5.0) as usize);
    h.state_mut().use_manual_clock();
    h.state_mut().session.set_time(Tick::ZERO);
    invoke(&mut h, "playback.toggle", json!({}));
    let fr = h.state().session.active_comp().unwrap().frame_rate;
    // Rendering keeps up: the frames ahead are rendered before the clock moves on.
    let settle = |h: &mut Harness<'_, EffectcraftApp>| {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while std::time::Instant::now() < deadline {
            h.step();
            let cur = fr.frame_at(h.state().session.time());
            let cached = h.state().frames.cached_frames(&series);
            if (1..=2).all(|k| cached.contains(&((cur + k) % 240))) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        panic!("frames ahead never cached");
    };
    for _ in 0..48 {
        settle(&mut h);
        h.state_mut().clock_mut().advance(1.0 / 24.0);
        h.step();
    }
    let pb = &h.state().playback;
    assert!(pb.playing);
    assert!(pb.pace >= 24.0 * 0.98, "plays at {} fps of 24", pb.pace);
    assert!(fr.frame_at(h.state().session.time()) >= 40, "the clock kept real time: {:?}", h.state().session.time());
}
