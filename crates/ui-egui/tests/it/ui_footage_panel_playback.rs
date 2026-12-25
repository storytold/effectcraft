//! The Footage panel's Play advances through the footage on a display whose frames are shorter
//! than half a footage frame (120 Hz on 30 fps), even though `footage.setTime` snaps to frames.

use effectcraft_engine::Session;
use effectcraft_engine::project::{Footage, FootageKind, ItemKind};
use effectcraft_engine::time::FrameRate;
use effectcraft_time::Tick;
use effectcraft_ui_egui::EffectcraftApp;
use egui_kittest::Harness;
use serde_json::json;

#[test]
fn play_advances_when_repaints_are_shorter_than_half_a_frame() {
    let mut s = Session::default();
    let footage = Footage {
        kind: FootageKind::Video,
        path: "clip.mp4".into(),
        width: 64,
        height: 36,
        has_video: true,
        duration: Tick::from_seconds_f64(4.0),
        frame_rate: FrameRate::FPS_30,
        ..Default::default()
    };
    let clip = std::sync::Arc::make_mut(&mut s.project).add_item("Clip", Default::default(), None, ItemKind::Footage(footage));
    s.execute("footage.open", json!({"item": clip.0})).unwrap();
    let mut h = Harness::builder()
        .with_size(egui::vec2(1600.0, 1000.0))
        .with_step_dt(1.0 / 120.0)
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(s));
    h.run_steps(4);
    let time = |h: &Harness<'_, EffectcraftApp>| h.state().session.state.footage_panel.as_ref().map(|v| v.time).unwrap_or(Tick::ZERO);
    let before = time(&h);
    crate::support::click(&mut h, "footage.play");
    h.run_steps(60);
    let after = time(&h);
    assert!(after > before + FrameRate::FPS_30.frame_duration(), "playback stalled: {before:?} -> {after:?}");
}
