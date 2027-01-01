//! The Label submenu and command rows need a common text edge. Extra row padding shifted commands by 6 pt.

use effectcraft_engine::Session;
use effectcraft_ui_egui::EffectcraftApp;
use effectcraft_ui_egui::dock::PanelKind;
use effectcraft_ui_egui::theme::ThemeKind;
use egui::accesskit::Role;
use egui::{Event, Modifiers, PointerButton, Rect, pos2, vec2};
use egui_kittest::Harness;
use egui_kittest::kittest::NodeT;
use serde_json::json;

/// The header menu's command rows (its Label ▸ submenu row is egui's own on every side).
const ROWS: [&str; 8] = ["Copy", "Paste", "Duplicate", "Rename", "Reset", "Remove", "Move Up", "Move Down"];

/// The first and last columns (in points) of `r` whose pixels differ from the band's most common colour, the row's fill, read in
/// the middle of the row from 3 points before its left edge to its right edge.
fn ink_span(image: &image::RgbaImage, scale: f32, r: Rect) -> Option<(f32, f32)> {
    let (y0, y1) = (((r.min.y + 4.0) * scale) as u32, ((r.max.y - 4.0) * scale) as u32);
    let (x0, x1) = (((r.min.x - 3.0) * scale).max(0.0) as u32, ((r.max.x * scale) as u32).min(image.width()));
    let mut counts = std::collections::HashMap::<[u8; 3], usize>::new();
    for y in y0..y1 {
        for x in x0..x1 {
            let p = image.get_pixel(x, y).0;
            *counts.entry([p[0], p[1], p[2]]).or_default() += 1;
        }
    }
    let fill = counts.into_iter().max_by_key(|&(_, k)| k)?.0;
    let inked = |x: u32| {
        (y0..y1).any(|y| {
            let p = image.get_pixel(x, y).0;
            (0..3).map(|i| u32::from(p[i].abs_diff(fill[i]))).sum::<u32>() > 60
        })
    };
    let first = (x0..x1).find(|&x| inked(x))?;
    let last = (x0..x1).rev().find(|&x| inked(x))?;
    Some((first as f32 / scale, (last + 1) as f32 / scale))
}

#[test]
fn an_effect_header_menu_is_as_wide_as_its_labels_and_starts_them_where_egui_did() {
    let _one_at_a_time = crate::gpu_test::lock();
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Menu", "width": 32, "height": 18, "frameRate": 30, "duration": 2})).unwrap();
    let lid = s.execute("layer.newSolid", json!({"name": "Controls", "color": "#40b080"})).unwrap()["layer"].as_u64().unwrap();
    let mut fx = [0u64; 2];
    for f in &mut fx {
        *f = s.execute("effect.apply", json!({"layers": [lid], "effect": "Point Control"})).unwrap()["effects"][0].as_u64().unwrap();
    }
    s.state.selected_layers = vec![effectcraft_engine::project::LayerId(lid)];
    s.state.selected_props.clear();
    let mut app = EffectcraftApp::new(s);
    app.show_panel(PanelKind::EffectControls);
    app.toggle_maximize(PanelKind::EffectControls);
    let mut h = Harness::builder()
        .with_size(vec2(1000.0, 700.0))
        .with_step_dt(1.0 / 60.0)
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| app);
    h.state_mut().session.prefs.general.language = "en".into();
    h.run_steps(4);
    let ctx = h.ctx.clone();
    h.state_mut().set_theme(&ctx, ThemeKind::Dark);
    h.run_steps(4);
    let header = h.state().auto.find(&format!("effectControls.effect.{}", fx[0])).expect("the first effect's header").rect;
    let p = pos2(header[0] + header[2] / 2.0, header[1] + header[3] / 2.0);
    h.input_mut().events.push(Event::PointerMoved(p));
    h.step();
    for pressed in [true, false] {
        h.input_mut().events.push(Event::PointerButton { pos: p, button: PointerButton::Secondary, pressed, modifiers: Modifiers::NONE });
        h.step();
    }
    // Off the rows (no hover plate) and long enough for egui's popup fade to finish on every side. The menu opens at the pointer,
    // its first row inside the header's own height.
    h.input_mut().events.push(Event::PointerMoved(pos2(5.0, 690.0)));
    h.run_steps(40);
    let mut rows: Vec<(String, Rect)> = h
        .root()
        .children_recursive()
        .filter(|n| matches!(n.accesskit_node().role(), Role::Button | Role::MenuItem))
        .filter_map(|n| {
            let a = n.accesskit_node();
            let label = a.label().unwrap_or_default();
            let b = a.bounding_box()?;
            let r = Rect::from_min_max(pos2(b.x0 as f32, b.y0 as f32), pos2(b.x1 as f32, b.y1 as f32));
            let below = r.min.y >= p.y && r.min.y < p.y + 400.0;
            (ROWS.contains(&label.as_str()) && below && (p.x - 40.0..p.x + 400.0).contains(&r.min.x)).then_some((label, r))
        })
        .collect();
    rows.sort_by(|a, b| a.1.min.y.total_cmp(&b.1.min.y));
    let names: Vec<&str> = rows.iter().map(|(label, _)| label.as_str()).collect();
    assert_eq!(names, ROWS, "the header menu is open with its command rows: {rows:?}");
    let style = h.ctx.global_style();
    let font = egui::TextStyle::Button.resolve(&style);
    let label_width = |label: &str| h.ctx.fonts_mut(|f| f.layout_no_wrap(label.into(), font.clone(), egui::Color32::WHITE).size().x);
    let (widest, widest_text) = ROWS.iter().map(|label| (*label, label_width(label))).max_by(|a, b| a.1.total_cmp(&b.1)).unwrap();
    let width = rows[0].1.width();
    eprintln!("action menu rows: {rows:?}; widest label {widest:?} {widest_text} pt");
    for (label, r) in &rows {
        assert!((r.width() - width).abs() < 0.5, "{label}: every command row is as wide as the menu's others ({width} pt): {rows:?}");
    }
    // egui's button: its label and the menu's 2 pt button padding on each side.
    assert!(
        width <= widest_text + 2.0 * 2.0 + 0.5,
        "the rows are as wide as egui's button for {widest:?} ({widest_text} pt + 2 x 2 pt), not {width} pt: {rows:?}"
    );
    let image = h.render().expect("the window renders");
    let scale = image.width() as f32 / 1000.0;
    for (label, r) in &rows {
        let (first, last) = ink_span(&image, scale, *r).unwrap_or_else(|| panic!("{label}: its label is drawn in {r:?}"));
        eprintln!("action menu row {label:?}: ink {first}..{last} in {:?}..{:?}", r.min.x, r.max.x);
        assert!((1.0..=4.5).contains(&(first - r.min.x)), "{label}: the label starts where egui's did, about 3 pt into the row, not {} pt", first - r.min.x);
        if *label == widest {
            // A label cut short (`Move Do…`) is several points narrower than its laid-out text.
            assert!(last - first >= widest_text - 4.0, "{label}: the widest label is drawn whole: ink {} pt of {widest_text} pt", last - first);
        }
    }
}
