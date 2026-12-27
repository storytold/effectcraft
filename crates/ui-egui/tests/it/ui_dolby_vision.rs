//! The Project panel's details name the Dolby Vision configuration a selected movie carries, on
//! its codec's line, inside the details header.

use effectcraft_engine::Session;
use effectcraft_engine::project::dolby_vision::{DolbyVisionSummary, captioned};
use effectcraft_engine::project::{Footage, FootageKind, ItemKind};
use effectcraft_time::Tick;
use effectcraft_ui_egui::EffectcraftApp;
use egui_kittest::Harness;
use serde_json::json;

/// The Project panel with an HEVC movie selected whose configuration is `dolby_vision`.
fn harness(dolby_vision: Option<DolbyVisionSummary>) -> Harness<'static, EffectcraftApp> {
    let mut s = Session::default();
    let footage = Footage {
        kind: FootageKind::Video,
        path: "/m/iphone.mov".into(),
        width: 64,
        height: 36,
        has_video: true,
        duration: Tick::from_seconds_f64(2.0),
        codec: "HEVC".into(),
        dolby_vision,
        ..Default::default()
    };
    let clip = std::sync::Arc::make_mut(&mut s.project).add_item("iphone.mov", Default::default(), None, ItemKind::Footage(footage));
    s.execute("project.select", json!({"items": [clip.0]})).unwrap();
    let mut h = Harness::builder()
        .with_size(egui::vec2(1600.0, 1000.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(s));
    h.run_steps(4);
    h
}

#[test]
fn the_project_panel_details_name_the_dolby_vision_configuration_on_the_codec_line() {
    let iphone = DolbyVisionSummary::from_record(&[1, 0, 0x10, 0x25, 0x40]).expect("an 8.4 record");
    let h = harness(Some(iphone));
    let line = h.state().auto.find("project.details.2").expect("the codec line").clone();
    assert_eq!(line.label, format!("HEVC, {}", captioned(&iphone, String::from)));
    // Inside the details header, above the search field below it, and no line is added.
    let search = h.state().auto.find("project.search").expect("the search field").clone();
    assert!(line.rect[1] + line.rect[3] <= search.rect[1], "{line:?} above {search:?}");
    assert!(h.state().auto.find("project.details.3").is_none(), "no fourth line");

    let h = harness(None);
    assert_eq!(h.state().auto.find("project.details.2").expect("the codec line").label, "HEVC");
}
