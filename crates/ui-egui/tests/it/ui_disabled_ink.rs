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
use egui_kittest::kittest::{NodeT, Queryable};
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

/// The glyph colour of each text shape painted inside `within` whose text is `text` (any text when `None`), with egui's
/// painter opacity in it: egui's disabled fade multiplies these colours (`Painter::multiply_opacity`).
fn inks(h: &Harness<'_, EffectcraftApp>, text: Option<&str>, within: egui::Rect) -> Vec<egui::Color32> {
    fn walk(shape: &egui::Shape, text: Option<&str>, within: egui::Rect, out: &mut Vec<egui::Color32>) {
        match shape {
            egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| walk(s, text, within, out)),
            egui::Shape::Text(t)
                if !t.galley.text().trim().is_empty()
                    && text.is_none_or(|x| t.galley.text().trim() == x)
                    && within.expand(1.0).contains_rect(t.galley.rect.translate(t.pos.to_vec2())) =>
            {
                let vertex = t.galley.rows.iter().flat_map(|r| r.row.visuals.mesh.vertices.iter()).map(|v| v.color).next();
                out.push(t.override_text_color.or(vertex.filter(|c| *c != egui::Color32::PLACEHOLDER)).unwrap_or(t.fallback_color));
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    for s in &h.output().shapes {
        walk(&s.shape, text, within, &mut out);
    }
    out
}

/// The last fill painted behind the middle of `within` (a rect at least half its height, and no taller than three times it).
fn fill_under(h: &Harness<'_, EffectcraftApp>, within: egui::Rect) -> egui::Color32 {
    fn walk(shape: &egui::Shape, within: egui::Rect, out: &mut Option<egui::Color32>) {
        match shape {
            egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| walk(s, within, out)),
            egui::Shape::Rect(r)
                if r.fill.a() > 0 && r.rect.contains(within.center()) && (within.height() / 2.0..=within.height() * 3.0).contains(&r.rect.height()) =>
            {
                *out = Some(r.fill);
            }
            _ => {}
        }
    }
    let mut out = None;
    for s in &h.output().shapes {
        walk(&s.shape, within, &mut out);
    }
    out.unwrap_or_else(|| panic!("a fill behind {within:?}"))
}

/// The luma of the premultiplied colour `c` painted over the opaque `bg`.
fn over(c: egui::Color32, bg: egui::Color32) -> f32 {
    let keep = 1.0 - f32::from(c.a()) / 255.0;
    let ch = |x: u8, b: u8| f32::from(x) + f32::from(b) * keep;
    0.2126 * ch(c.r(), bg.r()) + 0.7152 * ch(c.g(), bg.g()) + 0.0722 * ch(c.b(), bg.b())
}

/// How much of the enabled ink `enabled` (over `enabled_bg`) the disabled ink `disabled` (over `disabled_bg`) keeps.
fn share(disabled: egui::Color32, disabled_bg: egui::Color32, enabled: egui::Color32, enabled_bg: egui::Color32) -> f32 {
    (over(disabled, disabled_bg) - over(egui::Color32::TRANSPARENT, disabled_bg)).abs()
        / (over(enabled, enabled_bg) - over(egui::Color32::TRANSPARENT, enabled_bg)).abs()
}

/// A disabled ScriptUI list box's rows are Craft rows, which ink themselves disabled: egui's fade around the list (for its
/// egui scroll bar) does not dim them a second time. They keep at least egui's disabled share (0.5) of an enabled list's
/// row ink; before, a quarter. The rows stay inert to the pointer and report that they are disabled.
#[test]
fn a_disabled_list_box_dims_its_rows_once() {
    let mut s = effectcraft_host::session();
    s.execute("comp.new", json!({"name": "Main", "width": 320, "height": 180, "duration": 4})).unwrap();
    let mut h = Harness::builder()
        .with_size(egui::vec2(1400.0, 900.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(s));
    h.run_steps(3);
    let code = r#"
        var w = new Window("palette", "Lists");
        var off = w.add("listbox", undefined, ["One", "Two", "Three"]);
        off.enabled = false;
        var on = w.add("listbox", undefined, ["One", "Two", "Three"]);
        w.show();
    "#;
    let r = h.state_mut().session.execute("script.run", json!({"code": code, "name": "lists.jsx"})).unwrap();
    assert_eq!(r["ok"], true, "{r}");
    h.run_steps(4);
    let win = h.state().session.script_ui.windows[0].id;
    let list = |h: &Harness<'_, EffectcraftApp>, n: usize| {
        let e = h.state().auto.find(&format!("scriptui.{win}.{n}")).unwrap_or_else(|| panic!("list {n} is drawn"));
        egui::Rect::from_min_size(egui::pos2(e.rect[0], e.rect[1]), egui::vec2(e.rect[2], e.rect[3]))
    };
    let (off, on) = (list(&h, 1), list(&h, 2));
    let (dim, full) = (inks(&h, Some("Two"), off), inks(&h, Some("Two"), on));
    assert_eq!((dim.len(), full.len()), (1, 1), "one Two row in each list: {dim:?} {full:?}");
    let (off_bg, on_bg) = (fill_under(&h, off), fill_under(&h, on));
    assert_eq!((off_bg.a(), on_bg.a()), (255, 255), "both lists are filled opaque: {off_bg:?} {on_bg:?}");
    let kept = share(dim[0], off_bg, full[0], on_bg);
    assert!(kept >= 0.45, "the disabled list's row keeps egui's disabled share of the row ink: {kept:.2} ({:?} vs {:?})", dim[0], full[0]);
    // Inert: a click on the disabled list's row selects nothing; the same click on the enabled list's row selects it.
    let row = |h: &Harness<'_, EffectcraftApp>, list: egui::Rect| {
        h.query_all_by_label("Two")
            .filter_map(|n| n.accesskit_node().bounding_box().map(|b| (n.accesskit_node().is_disabled(), b)))
            .find(|(_, b)| list.contains(egui::pos2((b.x0 + b.x1) as f32 / 2.0, (b.y0 + b.y1) as f32 / 2.0)))
            .map(|(disabled, b)| (disabled, egui::pos2((b.x0 + b.x1) as f32 / 2.0, (b.y0 + b.y1) as f32 / 2.0)))
            .expect("the Two row's node")
    };
    let ((off_disabled, at_off), (on_disabled, at_on)) = (row(&h, off), row(&h, on));
    assert!(off_disabled && !on_disabled, "the disabled list's row says it is disabled, the enabled list's does not");
    for at in [at_off, at_on] {
        h.input_mut().events.push(egui::Event::PointerMoved(at));
        for pressed in [true, false] {
            h.input_mut().events.push(egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() });
        }
        h.run_steps(3);
    }
    let children = &h.state().session.script_ui.windows[0].root.children;
    assert!(children[0].selection.is_empty(), "the disabled list selects nothing: {:?}", children[0].selection);
    assert_eq!(children[1].selection, [1], "the enabled list selects the clicked row");
}

/// The Layer Style dialog's Angle, which Global Light sets (and disables), is a Craft number field: it inks itself
/// disabled, without egui's fade on top. It keeps at least egui's disabled share (0.5) of its enabled ink; before, a
/// quarter.
#[test]
fn a_layer_style_angle_set_by_global_light_is_dimmed_once() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Tail", "width": 640, "height": 360, "duration": 4})).unwrap();
    s.execute("layer.newSolid", json!({"name": "Plate", "color": "#406080", "width": 640, "height": 360})).unwrap();
    let mut h = Harness::builder()
        .with_size(egui::vec2(1400.0, 900.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(s));
    h.run_steps(3);
    let lid = h.state().session.active_comp().unwrap().layers[0].id.0;
    h.state_mut().session.execute("layer.select", json!({"layers": [lid]})).unwrap();
    let ctx = h.ctx.clone();
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "layer.style.dropShadow", json!({})).unwrap();
    h.run_steps(5);
    let field = |h: &Harness<'_, EffectcraftApp>| {
        let e = h.state().auto.find("dialog.layerStyle.value.dropShadow/angle").expect("the Angle field is drawn");
        egui::Rect::from_min_size(egui::pos2(e.rect[0], e.rect[1]), egui::vec2(e.rect[2], e.rect[3]))
    };
    let set = |h: &mut Harness<'_, EffectcraftApp>, on: bool| {
        h.state_mut().session.execute("prop.set", json!({"layer": lid, "path": "layerStyles/dropShadow/useGlobalLight", "value": on})).unwrap();
        h.run_steps(3);
    };
    set(&mut h, false);
    let (own, own_bg) = (inks(&h, None, field(&h)), fill_under(&h, field(&h)));
    set(&mut h, true);
    let (dim, dim_bg) = (inks(&h, None, field(&h)), fill_under(&h, field(&h)));
    assert!(!own.is_empty() && !dim.is_empty(), "the field shows its value: {own:?} {dim:?}");
    assert_eq!((own_bg.a(), dim_bg.a()), (255, 255), "the field is filled opaque, enabled and disabled (no egui fade on the fill): {own_bg:?} {dim_bg:?}");
    let kept = share(dim[0], dim_bg, own[0], own_bg);
    assert!(
        kept >= 0.45,
        "the Angle Global Light sets keeps egui's disabled share of its ink: {kept:.2} ({:?} on {dim_bg:?}, enabled {:?} on {own_bg:?})",
        dim[0],
        own[0]
    );
}
