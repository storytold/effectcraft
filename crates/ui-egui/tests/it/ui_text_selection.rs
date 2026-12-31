//! Selected text in a Craft text field shows egui's own selection colours from theme.rs (`visuals.selection`): the
//! theme's accent behind white text, as the egui text edits showed it, in Dark and in Light (egui_kittest, a real
//! render). `TEXT_SELECTION_SNAPSHOT=/abs/dir` also saves the rendered window for each theme.

use effectcraft_engine::Session;
use effectcraft_ui_egui::EffectcraftApp;
use effectcraft_ui_egui::theme::ThemeKind;
use egui::Color32;
use egui_kittest::Harness;
use serde_json::json;

fn close(got: [u8; 4], want: Color32) -> bool {
    got[..3].iter().zip(want.to_array()).all(|(a, b)| a.abs_diff(b) <= 3)
}

#[test]
fn a_selected_marker_comment_shows_the_host_selection_colours() {
    let _one_at_a_time = crate::gpu_test::lock();
    for (kind, name) in [(ThemeKind::Dark, "dark"), (ThemeKind::Light, "light")] {
        let mut s = Session::default();
        s.execute("comp.new", json!({"name": "Markers", "width": 640, "height": 360, "duration": 4})).unwrap();
        s.execute("comp.addMarker", json!({"time": 1.0, "comment": "Line one\nLine two\nLine three"})).unwrap();
        let mut h = Harness::builder()
            .with_size(egui::vec2(1440.0, 900.0))
            .with_context_setup(effectcraft_ui_egui::framework::install_headless)
            .build_eframe(move |_| EffectcraftApp::new(s));
        h.run_steps(4);
        let ctx = h.ctx.clone();
        h.state_mut().set_theme(&ctx, kind);
        h.run_steps(4);
        // The Composition Marker dialog opens with its comment focused and all of it selected.
        effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "markers.dialog", json!({"index": 0})).unwrap();
        h.run_steps(6);
        let tokens = h.state().tokens;
        assert_eq!(tokens.kind, kind);
        let r = h.state().auto.find("dialog.marker.comment").unwrap_or_else(|| panic!("the comment field is drawn ({name})")).rect;
        let image = h.render().expect("the dialog renders");
        if let Some(dir) = std::env::var_os("TEXT_SELECTION_SNAPSHOT") {
            image.save(std::path::Path::new(&dir).join(format!("marker-comment-selection-{name}.png"))).unwrap();
        }
        let scale = image.width() as f32 / 1440.0;
        // Inside the field, clear of its edge and focus ring (the ring is the accent in Dark): the selection behind the
        // three lines, and the selected text on it.
        let (mut fill, mut ink) = (0, 0);
        let (x0, y0, x1, y1) = (r[0] + 4.0, r[1] + 4.0, r[0] + r[2] - 4.0, r[1] + r[3] - 4.0);
        let (mut y, step) = (y0, 1.0 / scale);
        while y < y1 {
            let mut x = x0;
            while x < x1 {
                let px = image.get_pixel((x * scale) as u32, (y * scale) as u32).0;
                fill += usize::from(close(px, tokens.accent));
                ink += usize::from(close(px, Color32::WHITE));
                x += step;
            }
            y += step;
        }
        let px = |n: usize| n as f32 / (scale * scale);
        assert!(px(fill) > 1000.0, "{name}: the selected comment is filled with the theme accent {:?} ({} points)", tokens.accent, px(fill));
        assert!(px(ink) > 20.0, "{name}: the selected text is white on the accent ({} points)", px(ink));
    }
}
