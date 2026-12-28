//! A disabled Craft control is dimmed once, as egui dimmed the upstream widgets: the Composition Marker dialog's Cue
//! Point section, disabled while Cue Point is off, keeps at least egui's disabled share (`disabled_alpha`, 0.5) of the
//! ink the enabled "Cue Point" label has over the same panel, in Dark and in Light (egui_kittest, a real render).
//! Before, egui's fade dimmed the Craft disabled ink a second time, to a quarter. The disabled field is filled as egui
//! faded its inactive fill (half the field colour over the window). `DISABLED_INK_SNAPSHOT=/abs/dir`
//! also saves the rendered window for each theme.

use effectcraft_engine::Session;
use effectcraft_ui_egui::EffectcraftApp;
use effectcraft_ui_egui::theme::ThemeKind;
use egui_kittest::Harness;
use serde_json::json;

fn luma(px: [u8; 4]) -> f32 {
    0.2126 * f32::from(px[0]) + 0.7152 * f32::from(px[1]) + 0.0722 * f32::from(px[2])
}

#[test]
fn the_disabled_cue_point_section_is_dimmed_once() {
    let _one_at_a_time = crate::gpu_test::lock();
    for (kind, name) in [(ThemeKind::Dark, "dark"), (ThemeKind::Light, "light")] {
        let mut s = Session::default();
        s.execute("comp.new", json!({"name": "Markers", "width": 640, "height": 360, "duration": 4})).unwrap();
        s.execute("comp.addMarker", json!({"time": 1.0, "comment": "Cue"})).unwrap();
        let mut h = Harness::builder()
            .with_size(egui::vec2(1440.0, 900.0))
            .with_context_setup(effectcraft_ui_egui::framework::install_headless)
            .build_eframe(move |_| EffectcraftApp::new(s));
        h.run_steps(4);
        let ctx = h.ctx.clone();
        h.state_mut().set_theme(&ctx, kind);
        h.run_steps(4);
        effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "markers.dialog", json!({"index": 0})).unwrap();
        h.run_steps(6);
        assert!(!h.state().dialog_state().marker.cue, "{name}: the marker is not a cue point, so its section is disabled");
        let rect = |id: &str| h.state().auto.find(id).unwrap_or_else(|| panic!("{name}: {id} is drawn")).rect;
        let (cue, navigation, field) = (rect("dialog.marker.cue"), rect("dialog.marker.cue.navigation"), rect("dialog.marker.cue.name"));
        let image = h.render().expect("the dialog renders");
        if let Some(dir) = std::env::var_os("DISABLED_INK_SNAPSHOT") {
            image.save(std::path::Path::new(&dir).join(format!("marker-cue-disabled-{name}.png"))).unwrap();
        }
        let scale = image.width() as f32 / 1440.0;
        let light = kind == ThemeKind::Light;
        // The panel colour, and the strongest ink in a region (the darkest pixel in Light, the brightest in Dark).
        let panel = luma(image.get_pixel(((cue[0] + cue[2] + 40.0) * scale) as u32, ((cue[1] + 2.0) * scale) as u32).0);
        let ink = |x0: f32, y0: f32, x1: f32, y1: f32| {
            let mut best = panel;
            for y in (y0 * scale) as u32..(y1 * scale) as u32 {
                for x in (x0 * scale) as u32..(x1 * scale) as u32 {
                    let v = luma(image.get_pixel(x, y).0);
                    best = if light { best.min(v) } else { best.max(v) };
                }
            }
            best
        };
        // The "Cue Point" label right of its box, the "Name:" caption between the radios and its field.
        let enabled = ink(cue[0] + 20.0, cue[1] + 3.0, cue[0] + cue[2], cue[1] + cue[3] - 3.0);
        let caption = ink(navigation[0] + navigation[2] + 2.0, field[1] + 3.0, field[0] - 2.0, field[1] + field[3] - 3.0);
        let full = (enabled - panel).abs();
        assert!(full > 100.0, "{name}: the enabled label stands out from the panel ({enabled} on {panel})");
        let share = (caption - panel).abs() / full;
        assert!(
            share >= 0.45,
            "{name}: the disabled Name caption keeps egui's disabled share of the label ink: {share:.2} ({caption} on {panel}, enabled {enabled})"
        );
        // The "Navigation" radio's label, right of its indicator.
        let radio = ink(navigation[0] + 20.0, navigation[1] + 3.0, navigation[0] + navigation[2], navigation[1] + navigation[3] - 3.0);
        let share = (radio - panel).abs() / full;
        assert!(share >= 0.45, "{name}: the disabled Navigation label keeps egui's disabled share of the label ink: {share:.2} ({radio} on {panel})");
        // The empty disabled Name field is filled as egui faded its inactive fill: half the field colour over the window.
        let tokens = h.state().tokens;
        let want = tokens.field_bg.lerp_to_gamma(tokens.panel_bg, 0.5);
        let got = image.get_pixel(((field[0] + field[2] / 2.0) * scale) as u32, ((field[1] + field[3] / 2.0) * scale) as u32).0;
        assert!(
            got[..3].iter().zip(want.to_array()).all(|(a, b)| a.abs_diff(b) <= 3),
            "{name}: the disabled Name field is filled {got:?}, egui's faded field fill is {want:?}"
        );
    }
}
