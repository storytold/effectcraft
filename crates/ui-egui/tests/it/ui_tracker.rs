//! Headless checks for the Tracker panel and the viewer's track point widgets (egui_kittest, UI
//! logic only: no GPU needed).

use effectcraft_engine::Session;
use effectcraft_ui_egui::EffectcraftApp;
use effectcraft_ui_egui::dock::PanelKind;
use egui_kittest::Harness;
use serde_json::json;

fn app() -> EffectcraftApp {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Track", "width": 640, "height": 360, "duration": 2})).unwrap();
    s.execute("layer.newSolid", json!({"name": "Plate", "color": "#406080"})).unwrap();
    s.execute("layer.newSolid", json!({"name": "Target", "width": 80, "height": 80})).unwrap();
    s.execute("layer.select", json!({"layers": ["Plate"]})).unwrap();
    EffectcraftApp::new(s)
}

fn ids(h: &Harness<'_, EffectcraftApp>) -> Vec<String> {
    h.state().auto.previous.iter().chain(h.state().auto.elements.iter()).map(|e| e.id.clone()).collect()
}

fn rect(h: &Harness<'_, EffectcraftApp>, id: &str) -> egui::Rect {
    let e = h.state().auto.find(id).unwrap_or_else(|| panic!("no {id}"));
    egui::Rect::from_min_size(egui::pos2(e.rect[0], e.rect[1]), egui::vec2(e.rect[2], e.rect[3]))
}

#[test]
fn tracker_panel_and_track_point_widgets() {
    let mut h =
        Harness::builder().with_size(egui::vec2(1600.0, 1000.0)).with_context_setup(effectcraft_ui_egui::framework::install_headless).build_eframe(|_| app());
    h.state_mut().show_panel(PanelKind::Tracker);
    h.run_steps(3);
    let r = rect(&h, "tracker.trackMotion");
    h.input_mut().events.push(egui::Event::PointerMoved(r.center()));
    h.input_mut().events.push(egui::Event::PointerButton {
        pos: r.center(),
        button: egui::PointerButton::Primary,
        pressed: true,
        modifiers: Default::default(),
    });
    h.input_mut().events.push(egui::Event::PointerButton {
        pos: r.center(),
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: Default::default(),
    });
    h.run_steps(3);
    let st = h.state_mut().session.execute("track.status", json!({})).unwrap();
    assert_eq!(st["tracker"]["name"], "Tracker 1", "{st}");
    h.state_mut().session.execute("track.setPoint", json!({"point": 1, "featureSize": [60, 60], "searchSize": [120, 120]})).unwrap();
    h.state_mut().show_panel(PanelKind::Composition);
    h.run_steps(3);
    let all = ids(&h);
    for want in ["viewer.track.1.feature", "viewer.track.1.search", "viewer.track.1.attach", "viewer.track.1.feature.0", "viewer.track.1.search.2"] {
        assert!(all.iter().any(|i| i == want), "missing {want}");
    }
    let c0 = st["tracker"]["points"][0]["center"].clone();
    let fr = rect(&h, "viewer.track.1.feature");
    let zoom = {
        let a = rect(&h, "viewer.comp");
        a.width() / 640.0
    };
    let from = fr.center() + egui::vec2(15.0, 0.0);
    let to = from + egui::vec2(40.0, 20.0);
    h.input_mut().events.push(egui::Event::PointerMoved(from));
    h.input_mut().events.push(egui::Event::PointerButton { pos: from, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() });
    h.step();
    for i in 1..=8 {
        h.input_mut().events.push(egui::Event::PointerMoved(from + (to - from) * (i as f32 / 8.0)));
        h.step();
    }
    h.input_mut().events.push(egui::Event::PointerButton { pos: to, button: egui::PointerButton::Primary, pressed: false, modifiers: Default::default() });
    h.run_steps(2);
    let st = h.state_mut().session.execute("track.status", json!({})).unwrap();
    let c1 = &st["tracker"]["points"][0]["center"];
    let dx = c1[0].as_f64().unwrap() - c0[0].as_f64().unwrap();
    let dy = c1[1].as_f64().unwrap() - c0[1].as_f64().unwrap();
    assert!((dx - 40.0 / zoom as f64).abs() < 1.0 && (dy - 20.0 / zoom as f64).abs() < 1.0, "moved by ({dx}, {dy}) at zoom {zoom}");
    let undo = h.state().session.history.undo.iter().filter(|(l, _)| l == "Move Track Point").count();
    assert_eq!(undo, 2, "one undo step per drag");
    let ctx = h.ctx.clone();
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "track.optionsDialog", json!({})).unwrap();
    assert_eq!(h.state().dialog, Some(effectcraft_ui_egui::Dialog::TrackOptions));
    h.step();
    assert!(ids(&h).iter().any(|i| i == "dialog.trackOptions.ok"));
    h.run_steps(3);
    let channels = ["rgb", "luminance", "saturation"].map(|channel| rect(&h, &format!("dialog.trackOptions.channel.{channel}")));
    for pair in channels.windows(2) {
        assert!((pair[0].center().y - pair[1].center().y).abs() < 1.0, "the channel buttons share one row");
        assert!(pair[0].right() < pair[1].left(), "the channel labels have a gap between them");
    }
    h.state_mut().dialog = None;
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "track.editTargetDialog", json!({})).unwrap();
    assert_eq!(h.state().dialog, Some(effectcraft_ui_egui::Dialog::TrackTarget));
}

fn drag(h: &mut Harness<'_, EffectcraftApp>, from: egui::Pos2, to: egui::Pos2) {
    h.input_mut().events.push(egui::Event::PointerMoved(from));
    h.input_mut().events.push(egui::Event::PointerButton { pos: from, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() });
    h.step();
    for i in 1..=8 {
        h.input_mut().events.push(egui::Event::PointerMoved(from + (to - from) * (i as f32 / 8.0)));
        h.step();
    }
    h.input_mut().events.push(egui::Event::PointerButton { pos: to, button: egui::PointerButton::Primary, pressed: false, modifiers: Default::default() });
    h.run_steps(2);
}

/// #1067: zoomed out, a default track point's feature region is smaller on screen than the attach
/// point's grab area, which used to swallow every press inside it: the point itself could not be
/// grabbed. Inside the region off its centre moves the point at any zoom; the centre still grabs the
/// attach point.
#[test]
fn zoomed_out_track_point_can_be_grabbed() {
    for mag in [0.25f32, 0.5, 1.0] {
        let mut s = Session::default();
        s.execute("comp.new", json!({"name": "Track", "width": 1920, "height": 1080, "duration": 2})).unwrap();
        s.execute("layer.newSolid", json!({"name": "Plate", "color": "#406080"})).unwrap();
        s.execute("layer.select", json!({"layers": ["Plate"]})).unwrap();
        s.execute("track.motion", json!({})).unwrap();
        let mut h = Harness::builder()
            .with_size(egui::vec2(1600.0, 1000.0))
            .with_context_setup(effectcraft_ui_egui::framework::install_headless)
            .build_eframe(move |_| EffectcraftApp::new(s));
        h.state_mut().show_panel(PanelKind::Composition);
        h.run_steps(3);
        h.state_mut().ui.viewer.zoom = Some(mag);
        h.run_steps(3);
        let zoom = rect(&h, "viewer.comp").width() / 1920.0;
        let point = |h: &mut Harness<'_, EffectcraftApp>| h.state_mut().session.execute("track.status", json!({})).unwrap()["tracker"]["points"][0].clone();
        let p0 = point(&mut h);
        let fr = rect(&h, "viewer.track.1.feature");
        let from = fr.center() + egui::vec2(fr.width() * 0.35, 0.0);
        drag(&mut h, from, from + egui::vec2(40.0, 20.0));
        let p1 = point(&mut h);
        let dx = p1["center"][0].as_f64().unwrap() - p0["center"][0].as_f64().unwrap();
        let dy = p1["center"][1].as_f64().unwrap() - p0["center"][1].as_f64().unwrap();
        assert!((dx - 40.0 / zoom as f64).abs() < 1.0 && (dy - 20.0 / zoom as f64).abs() < 1.0, "{mag}×: the point moved by ({dx}, {dy}), {p1}");
        assert_eq!(p1["attachOffset"], p0["attachOffset"], "{mag}×: the attach point moves with the point");
        let fr = rect(&h, "viewer.track.1.feature");
        drag(&mut h, fr.center(), fr.center() + egui::vec2(40.0, 20.0));
        let p2 = point(&mut h);
        assert_eq!(p2["center"], p1["center"], "{mag}×: the centre grabs the attach point, not the point");
        assert_ne!(p2["attachOffset"], p1["attachOffset"], "{mag}×: the centre grabs the attach point");
        // Dragged out of the region, the attach point keeps its full grab area.
        assert_eq!(rect(&h, "viewer.track.1.attach").width(), 12.0, "{mag}×");
    }
}

/// #3900: a double-clicked layer opens in the Layer panel, where After Effects places track
/// points. The current track's points are drawn there too, and dragging one moves it in layer
/// pixels at the panel's own zoom, one undo step per drag.
#[test]
fn track_points_show_and_drag_in_the_layer_panel() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Track", "width": 1920, "height": 1080, "duration": 2})).unwrap();
    s.execute("layer.newSolid", json!({"name": "Plate", "width": 1280, "height": 720, "color": "#406080"})).unwrap();
    s.execute("layer.select", json!({"layers": ["Plate"]})).unwrap();
    s.execute("track.motion", json!({})).unwrap();
    let mut h = Harness::builder()
        .with_size(egui::vec2(1600.0, 1000.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(move |_| EffectcraftApp::new(s));
    h.state_mut().show_panel(PanelKind::Layer);
    h.run_steps(3);
    let all = ids(&h);
    for want in ["layerPanel.track.1.feature", "layerPanel.track.1.search", "layerPanel.track.1.attach"] {
        assert!(all.iter().any(|i| i == want), "missing {want} in the Layer panel");
    }
    let zoom = rect(&h, "layerPanel.canvas").width() as f64 / 1280.0;
    let point = |h: &mut Harness<'_, EffectcraftApp>| h.state_mut().session.execute("track.status", json!({})).unwrap()["tracker"]["points"][0].clone();
    let p0 = point(&mut h);
    let fr = rect(&h, "layerPanel.track.1.feature");
    let from = fr.center() + egui::vec2(fr.width() * 0.35, 0.0);
    drag(&mut h, from, from + egui::vec2(40.0, 20.0));
    let p1 = point(&mut h);
    let dx = p1["center"][0].as_f64().unwrap() - p0["center"][0].as_f64().unwrap();
    let dy = p1["center"][1].as_f64().unwrap() - p0["center"][1].as_f64().unwrap();
    assert!((dx - 40.0 / zoom).abs() < 1.0 && (dy - 20.0 / zoom).abs() < 1.0, "moved by ({dx}, {dy}) at zoom {zoom}");
    let undo = h.state().session.history.undo.iter().filter(|(l, _)| l == "Move Track Point").count();
    assert_eq!(undo, 1, "one undo step per drag");
    // The drawn point follows the move.
    let moved = rect(&h, "layerPanel.track.1.feature");
    assert!(moved.center().x > fr.center().x + 30.0 && moved.center().y > fr.center().y + 10.0, "{fr:?} → {moved:?}");
    // A second drag whose last move arrives in the same frame as the release ends where the
    // pointer was released, in an undo step of its own.
    let from = moved.center() + egui::vec2(moved.width() * 0.35, 0.0);
    let to = from + egui::vec2(-30.0, 24.0);
    h.event(egui::Event::PointerMoved(from));
    h.step();
    h.event(egui::Event::PointerButton { pos: from, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE });
    h.step();
    h.event(egui::Event::PointerMoved(from.lerp(to, 0.5)));
    h.step();
    h.event(egui::Event::PointerMoved(to));
    h.event(egui::Event::PointerButton { pos: to, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE });
    h.run_steps(3);
    let p2 = point(&mut h);
    let dx = p2["center"][0].as_f64().unwrap() - p1["center"][0].as_f64().unwrap();
    let dy = p2["center"][1].as_f64().unwrap() - p1["center"][1].as_f64().unwrap();
    assert!((dx + 30.0 / zoom).abs() < 1.0 && (dy - 24.0 / zoom).abs() < 1.0, "released at ({dx}, {dy}) at zoom {zoom}");
    let undo = h.state().session.history.undo.iter().filter(|(l, _)| l == "Move Track Point").count();
    assert_eq!(undo, 2, "one undo step per drag");
}

#[test]
fn a_layer_panel_track_drag_stops_when_the_current_track_changes() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Track", "width": 1920, "height": 1080, "duration": 2})).unwrap();
    s.execute("layer.newSolid", json!({"name": "Plate", "width": 1280, "height": 720, "color": "#406080"})).unwrap();
    s.execute("layer.select", json!({"layers": ["Plate"]})).unwrap();
    s.execute("track.motion", json!({})).unwrap();
    s.execute("track.motion", json!({})).unwrap();
    s.execute("track.select", json!({"tracker": "#1"})).unwrap();
    let mut h = Harness::builder()
        .with_size(egui::vec2(1600.0, 1000.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(move |_| EffectcraftApp::new(s));
    h.state_mut().show_panel(PanelKind::Layer);
    h.run_steps(3);
    let second = |h: &mut Harness<'_, EffectcraftApp>| {
        let s = &mut h.state_mut().session;
        let cur = s.state.current_track;
        s.execute("track.select", json!({"tracker": "#2"})).unwrap();
        let p = s.execute("track.status", json!({})).unwrap()["tracker"]["points"][0]["center"].clone();
        s.state.current_track = cur;
        p
    };
    let before = second(&mut h);
    let fr = rect(&h, "layerPanel.track.1.feature");
    let from = fr.center() + egui::vec2(fr.width() * 0.35, 0.0);
    let to = from + egui::vec2(40.0, 20.0);
    h.event(egui::Event::PointerMoved(from));
    h.step();
    h.event(egui::Event::PointerButton { pos: from, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE });
    h.step();
    h.event(egui::Event::PointerMoved(from.lerp(to, 0.3)));
    h.step();
    // An automation request switches the current track while the button is held.
    h.state_mut().session.execute("track.select", json!({"tracker": "#2"})).unwrap();
    h.step();
    for f in [0.6, 1.0] {
        h.event(egui::Event::PointerMoved(from.lerp(to, f)));
        h.step();
    }
    h.event(egui::Event::PointerButton { pos: to, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE });
    h.run_steps(3);
    assert_eq!(second(&mut h), before, "the drag on the first track moved the second one");
}

/// vangel76 on #4727: a track point drag stays on the frame where it began. When the time moves
/// under a held drag (`time.set`, a running preview), the drag ends instead of writing its point
/// on the new frame.
#[test]
fn a_layer_panel_track_drag_stops_when_the_time_changes() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Track", "width": 1920, "height": 1080, "duration": 2})).unwrap();
    s.execute("layer.newSolid", json!({"name": "Plate", "width": 1280, "height": 720, "color": "#406080"})).unwrap();
    s.execute("layer.select", json!({"layers": ["Plate"]})).unwrap();
    s.execute("track.motion", json!({})).unwrap();
    s.execute("time.set", json!({"time": 0.0})).unwrap();
    let mut h = Harness::builder()
        .with_size(egui::vec2(1600.0, 1000.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(move |_| EffectcraftApp::new(s));
    h.state_mut().show_panel(PanelKind::Layer);
    h.run_steps(3);
    // The point at `t`; the time goes back to the start afterwards.
    let at = |h: &mut Harness<'_, EffectcraftApp>, t: f64| {
        let s = &mut h.state_mut().session;
        s.execute("time.set", json!({"time": t})).unwrap();
        let p = s.execute("track.status", json!({})).unwrap()["tracker"]["points"][0]["center"].clone();
        s.execute("time.set", json!({"time": 0.0})).unwrap();
        p
    };
    let fr = rect(&h, "layerPanel.track.1.feature");
    let from = fr.center() + egui::vec2(fr.width() * 0.35, 0.0);
    let to = from + egui::vec2(40.0, 20.0);
    h.event(egui::Event::PointerMoved(from));
    h.step();
    h.event(egui::Event::PointerButton { pos: from, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE });
    h.step();
    h.event(egui::Event::PointerMoved(from.lerp(to, 0.3)));
    h.step();
    let when_the_time_moved = at(&mut h, 0.0);
    // The time moves on while the button is held.
    h.state_mut().session.execute("time.set", json!({"time": 0.5})).unwrap();
    h.step();
    for f in [0.6, 1.0] {
        h.event(egui::Event::PointerMoved(from.lerp(to, f)));
        h.step();
    }
    h.event(egui::Event::PointerButton { pos: to, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE });
    h.run_steps(3);
    h.state_mut().session.execute("time.set", json!({"time": 0.0})).unwrap();
    // The moves after the time changed wrote nothing: the point is where the drag left it then.
    assert_eq!(at(&mut h, 0.5), when_the_time_moved, "the drag went on writing after the time moved");
}
