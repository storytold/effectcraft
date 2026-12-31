//! Timeline context menus should match the editor’s window fill and field border in both themes.

use effectcraft_engine::Session;
use effectcraft_ui_egui::EffectcraftApp;
use effectcraft_ui_egui::theme::ThemeKind;
use egui::{Color32, Event, Modifiers, PointerButton, Rect};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use serde_json::json;

type H = Harness<'static, EffectcraftApp>;

fn harness(kind: ThemeKind) -> (H, u64) {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Main", "width": 320, "height": 180, "frameRate": 30, "duration": 4})).unwrap();
    let layer = s.execute("layer.newSolid", json!({"name": "Plate", "color": "#406080"})).unwrap()["layer"].as_u64().unwrap();
    let mut h = Harness::builder()
        .with_size(egui::vec2(1440.0, 900.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(move |_| EffectcraftApp::new(s));
    h.run_steps(3);
    let ctx = h.ctx.clone();
    h.state_mut().set_theme(&ctx, kind);
    h.state_mut().ui.timeline.open_layers.insert(layer);
    let props = h.state().session.active_comp().unwrap().layer(effectcraft_engine::project::LayerId(layer)).unwrap().props.clone();
    h.state_mut().ui.timeline.open_groups.insert(props.sub("transform").unwrap().uid);
    h.run_steps(4);
    (h, props.prop("transform/rotation").unwrap().uid)
}

/// The most common colour among `points` of `image` (points in egui points; the render may be scaled).
fn mode(image: &image::RgbaImage, scale: f32, points: impl Iterator<Item = egui::Pos2>) -> (Color32, usize, usize) {
    let mut counts = std::collections::HashMap::<[u8; 3], usize>::new();
    let mut n = 0;
    for p in points {
        let (x, y) = ((p.x * scale).round() as u32, (p.y * scale).round() as u32);
        if x < image.width() && y < image.height() {
            let px = image.get_pixel(x, y).0;
            *counts.entry([px[0], px[1], px[2]]).or_default() += 1;
            n += 1;
        }
    }
    let (c, k) = counts.into_iter().max_by_key(|&(_, k)| k).expect("pixels sampled");
    (Color32::from_rgb(c[0], c[1], c[2]), k, n)
}

fn close(a: Color32, b: Color32, d: u8) -> bool {
    a.r().abs_diff(b.r()) <= d && a.g().abs_diff(b.g()) <= d && a.b().abs_diff(b.b()) <= d
}

#[test]
fn a_context_menu_takes_the_window_fill_and_the_field_border() {
    let _one_at_a_time = crate::gpu_test::lock();
    for (kind, name) in [(ThemeKind::Dark, "dark"), (ThemeKind::Light, "light")] {
        let (mut h, rotation) = harness(kind);
        let dir = std::env::var_os("MENU_SURFACE_SNAPSHOT");
        if let Some(dir) = &dir {
            h.render().expect("renders").save(std::path::Path::new(dir).join(format!("menu-surface-closed-{name}.png"))).unwrap();
        }
        let e = h.state().auto.find(&format!("timeline.prop.{rotation}.name")).expect("the Rotation name").clone();
        let p = egui::pos2(e.rect[0] + e.rect[2] / 2.0, e.rect[1] + e.rect[3] / 2.0);
        for pressed in [true, false] {
            h.input_mut().events.push(Event::PointerMoved(p));
            h.input_mut().events.push(Event::PointerButton { pos: p, button: PointerButton::Secondary, pressed, modifiers: Modifiers::NONE });
            h.step();
        }
        // Long enough for any open animation to finish on both sides; the pointer moves off the rows first.
        h.input_mut().events.push(Event::PointerMoved(egui::pos2(5.0, 890.0)));
        h.run_steps(40);
        let rows: Vec<Rect> = ["Edit Value…", "Reset"]
            .iter()
            .filter_map(|label| h.query_by_label(label))
            .filter_map(|n| {
                n.accesskit_node().bounding_box().map(|b| Rect::from_min_max(egui::pos2(b.x0 as f32, b.y0 as f32), egui::pos2(b.x1 as f32, b.y1 as f32)))
            })
            .collect();
        assert!(!rows.is_empty(), "{name}: the property menu is open (Edit Value… / Reset rows)");
        let image = h.render().expect("renders");
        if let Some(dir) = &dir {
            image.save(std::path::Path::new(dir).join(format!("menu-surface-open-{name}.png"))).unwrap();
        }
        let scale = image.width() as f32 / 1440.0;
        let t = h.state().tokens;
        // The menu's rows, from AccessKit; their left edge is the body's start, the menu's frame lies a few points out.
        let left = rows.iter().map(|r| r.min.x).fold(f32::INFINITY, f32::min);
        let top = rows.iter().map(|r| r.min.y).fold(f32::INFINITY, f32::min);
        // Fill: the band between the row column's start and 3 points into it, down the first row (the inner padding and the
        // row's own leading space, never a glyph on either side).
        let fill = mode(&image, scale, (0..12).flat_map(|i| [egui::pos2(left - 2.0, top + 2.0 + i as f32), egui::pos2(left + 1.0, top + 2.0 + i as f32)]));
        // Edge: the darkest (Dark) / its own colour (Light) column in the 10 points left of the rows, sampled down the first row.
        let mut edges = Vec::new();
        for dx in 3..12 {
            let (c, k, n) = mode(&image, scale, (0..12).map(|i| egui::pos2(left - dx as f32, top + 2.0 + i as f32)));
            edges.push((dx, c, k, n));
        }
        eprintln!(
            "menu surface {name}: rows {rows:?}; fill {fill:?} (panel_bg {:?}); columns left of the rows (dx, colour, count, of) {edges:?} (field_border {:?})",
            t.panel_bg, t.field_border
        );
        assert!(close(fill.0, t.panel_bg, 3), "{name}: the menu is filled with the window colour {:?}, not {:?}", t.panel_bg, fill.0);
        assert!(
            edges.iter().any(|(_, c, k, n)| close(*c, t.field_border, 6) && k * 2 > *n),
            "{name}: a column left of the rows is the field border {:?}: {edges:?}",
            t.field_border
        );
    }
}
