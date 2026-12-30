//! #1306 (from #1072): a property driven by an expression shows its value in red, the expression
//! colour, in the Timeline, Effect Controls and the Properties panel, as in After Effects: scalars,
//! every part of a vector (with its separator) and both parts of an angle (with its sign), hovered
//! and dragged too, in dark and light themes. A disabled, removed or empty expression shows the
//! ordinary colour again. The tests read the colour the value text is painted with (the frame's
//! text shapes: the numbers are painted with an override colour, the separator and sign as plain
//! text), and require every expected part to be there.

use effectcraft_engine::Session;
use effectcraft_engine::project::render_queue::RenderStatus;
use effectcraft_engine::project::{LayerId, PropGroup};
use effectcraft_ui_egui::EffectcraftApp;
use effectcraft_ui_egui::dock::PanelKind;
use effectcraft_ui_egui::theme::{ThemeKind, contrast_ratio};
use egui::accesskit::Role;
use egui::epaint::Shape;
use egui::{Color32, Event, Modifiers, PointerButton, Pos2, Rect, pos2, vec2};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use serde_json::json;

const TIMELINE: &str = "timeline.prop";
const EFFECT_CONTROLS: &str = "effectControls.prop";
const PROPERTIES: &str = "properties.prop";

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    /// Two components (X, Y).
    Vector,
    /// Revolutions, sign and degrees.
    Angle,
    Scalar,
}

/// A property whose value the tests check, and the panels that must show it.
#[derive(Clone, Copy, Debug)]
struct Checked {
    uid: u64,
    kind: Kind,
    panels: &'static [&'static str],
}

/// A comp with one solid and the Transform effect on it.
struct Ids {
    layer: u64,
    /// Transform Position, Rotation and Opacity (Timeline and Properties panel), and the Transform
    /// effect's Position, Rotation and Opacity (Effect Controls).
    driven: [Checked; 6],
    /// Transform Scale: no expression.
    scale: Checked,
}

fn setup() -> (Harness<'static, EffectcraftApp>, Ids) {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "E", "width": 320, "height": 180, "duration": 4})).unwrap();
    let l = s.execute("layer.newSolid", json!({"color": "#406080"})).unwrap()["layer"].as_u64().unwrap();
    let fx = s.execute("effect.apply", json!({"layers": [l], "effect": "Transform"})).unwrap()["effects"][0].as_u64().unwrap();
    let layer = s.active_comp().unwrap().layer(LayerId(l)).unwrap().clone();
    let uid = |path: &str| layer.props.prop(path).unwrap_or_else(|| panic!("no {path}")).uid;
    let g: &PropGroup = layer.props.find_group(fx).unwrap();
    let fuid = |m: &str| g.get(m).unwrap_or_else(|| panic!("no effect {m}")).uid;
    const LAYER: &[&str] = &[TIMELINE, PROPERTIES];
    const EFFECT: &[&str] = &[EFFECT_CONTROLS];
    let c = |uid, kind, panels| Checked { uid, kind, panels };
    let ids = Ids {
        layer: l,
        driven: [
            c(uid("transform/position"), Kind::Vector, LAYER),
            c(uid("transform/rotation"), Kind::Angle, LAYER),
            c(uid("transform/opacity"), Kind::Scalar, LAYER),
            c(fuid("position"), Kind::Vector, EFFECT),
            c(fuid("rotation"), Kind::Angle, EFFECT),
            c(fuid("opacity"), Kind::Scalar, EFFECT),
        ],
        scale: c(uid("transform/scale"), Kind::Vector, LAYER),
    };
    let transform = layer.props.sub("transform").unwrap().uid;
    s.state.selected_layers = vec![LayerId(l)];
    let mut app = EffectcraftApp::new(s);
    app.show_panel(PanelKind::EffectControls);
    app.ui.timeline.open_layers.insert(l);
    app.ui.timeline.open_groups.insert(transform);
    let mut h = Harness::builder().with_size(vec2(1600.0, 1000.0)).with_context_setup(effectcraft_ui_egui::framework::install_headless).build_eframe(|_| app);
    h.run_steps(4);
    (h, ids)
}

fn set_expression(h: &mut Harness<'_, EffectcraftApp>, ids: &Ids, prop: u64, p: &serde_json::Value) {
    let mut p = p.clone();
    p["layer"] = json!(ids.layer);
    p["prop"] = json!(prop);
    h.state_mut().session.execute("prop.setExpression", p).unwrap();
}

fn set_theme(h: &mut Harness<'_, EffectcraftApp>, theme: ThemeKind) {
    let ctx = h.ctx.clone();
    h.state_mut().set_theme(&ctx, theme);
    h.run_steps(3);
}

fn rect_of(h: &Harness<'_, EffectcraftApp>, id: &str) -> Rect {
    let e = h.state().auto.find(id).unwrap_or_else(|| panic!("no {id}: the part isn't shown"));
    Rect::from_min_size(pos2(e.rect[0], e.rect[1]), vec2(e.rect[2], e.rect[3]))
}

/// The area of `c`'s value in `panel`, every expected part required: both components of a vector,
/// the revolutions and degrees of an angle (the separator and sign lie between them).
fn value_area(h: &Harness<'_, EffectcraftApp>, panel: &str, c: Checked) -> Rect {
    let uid = c.uid;
    match c.kind {
        Kind::Vector => rect_of(h, &format!("{panel}.{uid}.value.0")).union(rect_of(h, &format!("{panel}.{uid}.value.1"))),
        Kind::Angle => rect_of(h, &format!("{panel}.{uid}.revolutions")).union(rect_of(h, &format!("{panel}.{uid}.value"))),
        Kind::Scalar => rect_of(h, &format!("{panel}.{uid}.value")),
    }
}

/// The text painted inside `area` in the last frame, with its colour.
fn texts(h: &Harness<'_, EffectcraftApp>, area: Rect) -> Vec<(String, Color32)> {
    fn walk(s: &Shape, area: Rect, out: &mut Vec<(String, Color32)>) {
        match s {
            Shape::Vec(v) => v.iter().for_each(|s| walk(s, area, out)),
            Shape::Text(t) if area.expand(1.0).contains_rect(t.visual_bounding_rect()) && !t.galley.text().trim().is_empty() => {
                out.push((t.galley.text().trim().to_string(), t.override_text_color.unwrap_or(t.fallback_color)));
            }
            _ => {}
        }
    }
    let mut out = vec![];
    for c in &h.output().shapes {
        walk(&c.shape, area, &mut out);
    }
    out
}

/// `c`'s value in `panel` shows every part, all in `want`: two numbers and (in the Timeline) the
/// `,` of a vector, the revolutions, sign and degrees of an angle, the number of a scalar.
fn assert_value(h: &Harness<'_, EffectcraftApp>, panel: &str, c: Checked, want: Color32, what: &str) {
    let shown = texts(h, value_area(h, panel, c));
    let numbers = shown.iter().filter(|(s, _)| s.chars().any(|ch| ch.is_ascii_digit())).count();
    let has = |text: &str| shown.iter().any(|(s, _)| s == text);
    let ctx = format!("{what}: {:?} @{} in {panel}: {shown:?}", c.kind, c.uid);
    match c.kind {
        Kind::Vector => {
            assert!(numbers >= 2, "{ctx}: both components");
            if panel == TIMELINE {
                assert!(has(","), "{ctx}: the separator");
            }
        }
        Kind::Angle => {
            assert!(numbers >= 2, "{ctx}: revolutions and degrees");
            assert!(has("+") || has("-"), "{ctx}: the sign");
        }
        Kind::Scalar => assert!(numbers >= 1, "{ctx}: the number"),
    }
    assert!(shown.iter().all(|(_, col)| *col == want), "{ctx}: want {want:?}");
}

/// Every checked property in every panel it belongs to.
fn assert_all(h: &Harness<'_, EffectcraftApp>, checked: &[Checked], want: Color32, what: &str) {
    for c in checked {
        for panel in c.panels {
            assert_value(h, panel, *c, want, what);
        }
    }
}

/// Expression-driven values are red in every panel, in both themes; Scale (none) stays blue.
#[test]
fn expression_driven_values_are_red_in_every_panel() {
    let (mut h, ids) = setup();
    for c in ids.driven {
        set_expression(&mut h, &ids, c.uid, &json!({"expression": "value"}));
    }
    for theme in [ThemeKind::Dark, ThemeKind::Light] {
        set_theme(&mut h, theme);
        let t = h.state().tokens;
        assert_ne!(t.expr_text, t.hot_text);
        assert_all(&h, &ids.driven, t.expr_text, &format!("{theme:?} expression"));
        assert_all(&h, &[ids.scale], t.hot_text, &format!("{theme:?} no expression"));
    }
}

/// Disabled, removed or whitespace-only: the ordinary colour; enabled again: red. Every part of
/// every value is checked again after each change, in both themes.
#[test]
fn expression_state_changes_switch_the_colour() {
    let (mut h, ids) = setup();
    let states = [
        (json!({"expression": "value"}), true, "enabled"),
        (json!({"enabled": false}), false, "disabled"),
        (json!({"enabled": true}), true, "enabled again"),
        (json!({"expression": ""}), false, "removed"),
        (json!({"expression": "value"}), true, "set again"),
        (json!({"expression": "   "}), false, "whitespace only"),
    ];
    for theme in [ThemeKind::Dark, ThemeKind::Light] {
        set_theme(&mut h, theme);
        let t = h.state().tokens;
        for (p, red, what) in &states {
            for c in ids.driven {
                set_expression(&mut h, &ids, c.uid, p);
            }
            h.run_steps(3);
            let want = if *red { t.expr_text } else { t.hot_text };
            assert_all(&h, &ids.driven, want, &format!("{theme:?} {what}"));
            assert_all(&h, &[ids.scale], t.hot_text, &format!("{theme:?} {what}: Scale"));
        }
    }
}

/// Whether the last frame painted a rectangle filled with `fill` that contains `at`.
fn is_on_fill(h: &Harness<'_, EffectcraftApp>, at: Pos2, fill: Color32) -> bool {
    fn walk(s: &Shape, at: Pos2, fill: Color32) -> bool {
        match s {
            Shape::Vec(v) => v.iter().any(|s| walk(s, at, fill)),
            Shape::Rect(r) => r.fill == fill && r.rect.contains(at),
            _ => false,
        }
    }
    h.output().shapes.iter().any(|c| walk(&c.shape, at, fill))
}

/// The colours of the lines and filled shapes painted inside `area` in the last frame (an icon's
/// strokes and fills).
fn line_colors(h: &Harness<'_, EffectcraftApp>, area: Rect) -> Vec<Color32> {
    fn walk(s: &Shape, area: Rect, out: &mut Vec<Color32>) {
        match s {
            Shape::Vec(v) => v.iter().for_each(|s| walk(s, area, out)),
            Shape::LineSegment { points, stroke } if points.iter().all(|p| area.contains(*p)) => out.push(stroke.color),
            Shape::Path(p) if p.points.iter().all(|p| area.contains(*p)) => {
                if let egui::epaint::ColorMode::Solid(c) = p.stroke.color {
                    out.push(c);
                }
                out.push(p.fill);
            }
            _ => {}
        }
    }
    let mut out = vec![];
    for c in &h.output().shapes {
        walk(&c.shape, area, &mut out);
    }
    out.retain(|c| c.a() > 0);
    out
}

/// The colour the rectangles painted over `at` in the last frame add up to.
fn fill_at(h: &Harness<'_, EffectcraftApp>, at: Pos2) -> Color32 {
    fn walk(s: &Shape, at: Pos2, under: &mut Color32) {
        match s {
            Shape::Vec(v) => v.iter().for_each(|s| walk(s, at, under)),
            Shape::Rect(r) if r.rect.contains(at) => *under = under.blend(r.fill),
            _ => {}
        }
    }
    let mut out = Color32::BLACK;
    h.output().shapes.iter().for_each(|c| walk(&c.shape, at, &mut out));
    out
}

/// Charcoal: the icon of each quick-start tile on the Home page, resting and hovered, has 3:1
/// contrast on its tinted badge.
#[test]
fn charcoal_home_tile_icons_stand_out_on_their_badge() {
    let mut app = EffectcraftApp::new(Session::default());
    app.ui.start_screen = true;
    let mut h = Harness::builder().with_size(vec2(1400.0, 900.0)).with_context_setup(effectcraft_ui_egui::framework::install_headless).build_eframe(|_| app);
    set_theme(&mut h, ThemeKind::Charcoal);
    let mut weak = vec![];
    for id in ["app.newComp", "file.openDemoProject", "file.import", "templates"] {
        let tile = rect_of(&h, &format!("home.{id}"));
        let icon = tile.left_center() + vec2(30.0, 0.0);
        for (state, at) in [("resting", pos2(5.0, 5.0)), ("hovered", tile.center())] {
            hover(&mut h, at);
            let badge = fill_at(&h, icon);
            assert_ne!(badge, fill_at(&h, tile.right_center() - vec2(4.0, 0.0)), "{id} {state}: the icon is on a tinted badge");
            let colors = line_colors(&h, tile);
            assert!(!colors.is_empty(), "{id} {state}: the icon is shown");
            for color in colors {
                let ratio = contrast_ratio(color, badge);
                if ratio < 3.0 {
                    weak.push(format!("{id} {state}: {color:?} is {ratio:.2}:1 on {badge:?}"));
                }
            }
        }
    }
    assert!(weak.is_empty(), "{}", weak.join("\n"));
}

/// Charcoal: the names and values the Timeline paints on a selected property's row, ordinary and
/// expression-driven, resting and hovered, have 4.5:1 contrast on that row's fill; the linked
/// Constrain Proportions icon has 3:1.
#[test]
fn charcoal_selected_property_rows_are_readable() {
    let (mut h, ids) = setup();
    let driven = ids.driven[2];
    set_expression(&mut h, &ids, driven.uid, &json!({"expression": "value"}));
    h.state_mut().session.state.selected_props = vec![(LayerId(ids.layer), driven.uid), (LayerId(ids.layer), ids.scale.uid)];
    set_theme(&mut h, ThemeKind::Charcoal);
    let selected = h.state().tokens.row_selected;
    for c in [ids.scale, driven] {
        let value = value_area(&h, TIMELINE, c);
        let name = rect_of(&h, &format!("{TIMELINE}.{}.name", c.uid));
        for at in [pos2(5.0, 5.0), value.left_center() + vec2(4.0, 0.0)] {
            hover(&mut h, at);
            for (what, area) in [("name", name), ("value", value)] {
                assert!(is_on_fill(&h, area.center(), selected), "@{} {what}: on the selected row's fill", c.uid);
                let shown = texts(&h, area);
                assert!(!shown.is_empty(), "@{} {what}: text is shown", c.uid);
                for (text, color) in shown {
                    let ratio = contrast_ratio(color, selected);
                    assert!(ratio >= 4.5, "@{} {what} {text:?}, pointer at {at:?}: {color:?} is {ratio:.2}:1 on the selected row", c.uid);
                }
            }
        }
    }
    let link = rect_of(&h, &format!("{TIMELINE}.{}.link", ids.scale.uid));
    assert!(is_on_fill(&h, link.center(), selected), "the link icon is on the selected row's fill");
    let strokes = line_colors(&h, link);
    assert!(!strokes.is_empty(), "the link icon is shown");
    for color in strokes {
        let ratio = contrast_ratio(color, selected);
        assert!(ratio >= 3.0, "linked Constrain Proportions: {color:?} is {ratio:.2}:1 on the selected row");
    }
}

/// Charcoal: the In, Out and Duration timecodes of a selected layer's row, resting and hovered,
/// have 4.5:1 contrast on that row's fill.
#[test]
fn charcoal_selected_layer_timecodes_are_readable() {
    let (mut h, ids) = setup();
    set_theme(&mut h, ThemeKind::Charcoal);
    let ctx = h.ctx.clone();
    for column in ["in", "out", "duration"] {
        effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "timeline.column", json!({"column": column, "visible": true})).unwrap();
        // Wide enough for the whole timecode, which `texts` needs.
        h.state_mut().ui.timeline.column_widths.insert(column.into(), 100.0);
    }
    h.run_steps(3);
    let selected = h.state().tokens.row_selected;
    for column in ["in", "out", "duration"] {
        let cell = rect_of(&h, &format!("timeline.layer.{}.{column}", ids.layer));
        for at in [pos2(5.0, 5.0), cell.center()] {
            hover(&mut h, at);
            assert!(is_on_fill(&h, cell.center(), selected), "{column}: on the selected row's fill");
            let shown = texts(&h, cell);
            assert!(!shown.is_empty(), "{column}: a timecode is shown");
            for (text, color) in shown {
                let ratio = contrast_ratio(color, selected);
                assert!(ratio >= 4.5, "{column} {text:?}, pointer at {at:?}: {color:?} is {ratio:.2}:1 on the selected row");
            }
        }
    }
}

/// Charcoal: the Render Queue's "Needs Output" and "Failed" on a selected item's row have 4.5:1
/// contrast on that row's fill.
#[test]
fn charcoal_selected_render_queue_status_is_readable() {
    let (mut h, _) = setup();
    let comp = h.state().session.state.active_comp.unwrap().0;
    h.state_mut().session.execute("renderQueue.add", json!({"comp": comp})).unwrap();
    h.state_mut().show_panel(PanelKind::RenderQueue);
    set_theme(&mut h, ThemeKind::Charcoal);
    let selected = h.state().tokens.row_selected;
    let row = rect_of(&h, "renderQueue.item.1.row");
    click(&mut h, pos2(row.max.x - 4.0, row.center().y));
    for (status, shown) in [(RenderStatus::NeedsOutput, "Needs Output"), (RenderStatus::Failed("disk full".into()), "Failed")] {
        std::sync::Arc::make_mut(&mut h.state_mut().session.project).render_queue[0].status = status;
        h.run_steps(3);
        assert!(is_on_fill(&h, row.center(), selected), "{shown}: the row is selected");
        let painted = texts(&h, row);
        let (text, color) = painted.iter().find(|(s, _)| s.starts_with(shown)).unwrap_or_else(|| panic!("no {shown}: {painted:?}"));
        let ratio = contrast_ratio(*color, selected);
        assert!(ratio >= 4.5, "{text:?}: {color:?} is {ratio:.2}:1 on the selected row");
    }
}

fn click(h: &mut Harness<'_, EffectcraftApp>, at: Pos2) {
    hover(h, at);
    for pressed in [true, false] {
        h.input_mut().events.push(Event::PointerButton { pos: at, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE });
        h.step();
    }
    h.run_steps(3);
}

fn press(h: &mut Harness<'_, EffectcraftApp>, key: egui::Key) {
    for pressed in [true, false] {
        h.input_mut().events.push(Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: Modifiers::NONE });
        h.step();
    }
    h.run_steps(3);
}

/// The colours of the outlines drawn on a row that has the selected fill (its keyboard focus ring).
fn selected_row_outlines(h: &Harness<'_, EffectcraftApp>) -> Vec<Color32> {
    fn walk<'a>(s: &'a Shape, out: &mut Vec<&'a egui::epaint::RectShape>) {
        match s {
            Shape::Vec(v) => v.iter().for_each(|s| walk(s, out)),
            Shape::Rect(r) => out.push(r),
            _ => {}
        }
    }
    let mut rects = vec![];
    for c in &h.output().shapes {
        walk(&c.shape, &mut rects);
    }
    let selected = h.state().tokens.row_selected;
    let rows: Vec<Rect> = rects.iter().filter(|r| r.fill == selected).map(|r| r.rect).collect();
    rects
        .iter()
        .filter(|r| r.stroke.width > 0.0 && r.stroke.color.a() > 0)
        .filter(|r| rows.iter().any(|f| (f.min - r.rect.min).length() <= 1.5 && (f.max - r.rect.max).length() <= 1.5))
        .map(|r| r.stroke.color)
        .collect()
}

/// Charcoal: the keyboard focus ring of a selected row has 3:1 contrast on that row's fill, in the
/// Render Queue, the Project panel, Effects & Presets and the import dialog.
#[test]
fn charcoal_focus_ring_stands_out_on_a_selected_row() {
    let (mut h, _) = setup();
    let comp = h.state().session.state.active_comp.unwrap().0;
    h.state_mut().session.execute("renderQueue.add", json!({"comp": comp})).unwrap();
    set_theme(&mut h, ThemeKind::Charcoal);
    let selected = h.state().tokens.row_selected;
    let mut weak = vec![];
    let mut check = |h: &Harness<'_, EffectcraftApp>, list: &str| {
        let rings = selected_row_outlines(h);
        assert!(!rings.is_empty(), "{list}: a selected row shows its focus ring");
        for color in rings {
            let ratio = contrast_ratio(color, selected);
            if ratio < 3.0 {
                weak.push(format!("{list}: {color:?} is {ratio:.2}:1 on the selected row"));
            }
        }
    };

    h.state_mut().show_panel(PanelKind::RenderQueue);
    h.run_steps(3);
    let item = h.query_all_by_role(Role::TreeItem).find(|n| n.accesskit_node().label().is_some_and(|l| l.starts_with("1. "))).unwrap();
    item.focus();
    h.run_steps(3);
    check(&h, "Render Queue");

    h.state_mut().show_panel(PanelKind::Project);
    h.run_steps(3);
    let project = h.state().session.project.clone();
    let name = project.items.values().find(|i| i.id.0 == comp).unwrap().name.clone();
    h.get_by_role_and_label(Role::TreeItem, &format!("{name}, Composition")).focus();
    h.run_steps(3);
    press(&mut h, egui::Key::ArrowDown);
    press(&mut h, egui::Key::ArrowUp);
    check(&h, "Project");

    h.state_mut().show_panel(PanelKind::EffectsPresets);
    h.run_steps(3);
    let category = h.state().auto.elements.iter().find(|e| e.id.starts_with("effects.category.")).unwrap().label.clone();
    h.get_by_role_and_label(Role::TreeItem, &category).focus();
    h.run_steps(3);
    press(&mut h, egui::Key::ArrowDown);
    check(&h, "Effects & Presets");

    let dir = std::env::temp_dir().join(format!("effectcraft-charcoal-ring-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("folder")).unwrap();
    h.state_mut().hooks.import_browser = true;
    h.state_mut().session.state.media_browser.folder = Some(dir.to_string_lossy().into_owned());
    let ctx = h.ctx.clone();
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "file.import", json!({})).unwrap();
    h.run_steps(5);
    press(&mut h, egui::Key::ArrowDown);
    check(&h, "import dialog");
    std::fs::remove_dir_all(&dir).unwrap();

    assert!(weak.is_empty(), "{}", weak.join("\n"));
}

/// Charcoal: text links are painted in the readable accent text colour, not the darker fill accent:
/// the Properties panel's transform Reset, resting and hovered, and egui's own hyperlinks.
#[test]
fn charcoal_links_are_readable() {
    let (mut h, _) = setup();
    set_theme(&mut h, ThemeKind::Charcoal);
    let t = h.state().tokens;
    let reset = rect_of(&h, "properties.transform.reset");
    for at in [pos2(5.0, 5.0), reset.center()] {
        hover(&mut h, at);
        assert!(is_on_fill(&h, reset.center(), t.panel_bg), "Reset is on the panel's fill");
        let shown = texts(&h, reset);
        assert!(!shown.is_empty(), "Reset is shown");
        for (text, color) in shown {
            let ratio = contrast_ratio(color, t.panel_bg);
            assert!(ratio >= 4.5, "{text:?}, pointer at {at:?}: {color:?} is {ratio:.2}:1 on the panel");
        }
    }
    assert_eq!(h.ctx.global_style().visuals.hyperlink_color, t.accent_text, "hyperlinks");
}

/// Charcoal: the small icons that show a state in the accent colour are painted in the readable
/// accent text colour, not the darker fill accent, wherever they are: the linked Constrain
/// Proportions icon in the Timeline, Properties and Essential Graphics, and a favourite theme's star
/// in Settings.
#[test]
fn charcoal_small_accent_icons_use_the_accent_text_colour() {
    let (mut h, ids) = setup();
    let control = h.state_mut().session.execute("essential.addProperty", json!({"layer": ids.layer, "path": "transform/scale"})).unwrap()["controls"][0]
        .as_u64()
        .unwrap();
    h.state_mut().set_pref("appearance.favoriteThemes", json!(["light"])).unwrap();
    set_theme(&mut h, ThemeKind::Charcoal);
    let t = h.state().tokens;
    assert_ne!(t.accent, t.accent_text, "Charcoal tells the two accents apart");
    let mut wrong = vec![];
    let mut check = |h: &Harness<'_, EffectcraftApp>, id: &str| {
        let colors = line_colors(h, rect_of(h, id));
        assert!(!colors.is_empty(), "{id}: the icon is shown");
        if colors.iter().any(|c| *c != t.accent_text) {
            wrong.push(format!("{id}: {colors:?}"));
        }
    };
    check(&h, &format!("{TIMELINE}.{}.link", ids.scale.uid));
    h.state_mut().show_panel(PanelKind::Properties);
    h.run_steps(3);
    check(&h, &format!("{PROPERTIES}.{}.constrain", ids.scale.uid));
    h.state_mut().show_panel(PanelKind::EssentialGraphics);
    h.run_steps(3);
    check(&h, &format!("essential.control.{control}.value.link"));
    let ctx = h.ctx.clone();
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "app.settings", json!({"page": "appearance"})).unwrap();
    h.run_steps(3);
    check(&h, "settings.appearance.favoriteThemes.light");
    assert!(wrong.is_empty(), "not {:?}:\n{}", t.accent_text, wrong.join("\n"));
}

/// The outlines painted exactly round `rect` in the last frame.
fn outlines(h: &Harness<'_, EffectcraftApp>, rect: Rect) -> Vec<Color32> {
    fn walk(s: &Shape, rect: Rect, out: &mut Vec<Color32>) {
        match s {
            Shape::Vec(v) => v.iter().for_each(|s| walk(s, rect, out)),
            Shape::Rect(r) if r.rect == rect && r.stroke.width > 0.0 && r.stroke.color.a() > 0 => out.push(r.stroke.color),
            _ => {}
        }
    }
    let mut out = vec![];
    for c in &h.output().shapes {
        walk(&c.shape, rect, &mut out);
    }
    out
}

/// Charcoal draws a light edge round an unselected layer's bar; the other themes draw none.
#[test]
fn only_charcoal_edges_an_unselected_layer_bar() {
    let (mut h, ids) = setup();
    h.state_mut().session.state.selected_layers.clear();
    for theme in [ThemeKind::Charcoal, ThemeKind::Dark, ThemeKind::Darker, ThemeKind::Light] {
        set_theme(&mut h, theme);
        let bar = rect_of(&h, &format!("timeline.layer.{}.bar", ids.layer));
        assert_eq!(!outlines(&h, bar).is_empty(), theme == ThemeKind::Charcoal, "{theme:?}");
    }
}

fn hover(h: &mut Harness<'_, EffectcraftApp>, at: Pos2) {
    h.input_mut().events.push(Event::PointerMoved(at));
    h.run_steps(2);
}

/// Hovering a value (an ordinary one takes the hover accent) keeps an expression-driven one red,
/// in every panel and both themes.
#[test]
fn a_hovered_expression_value_stays_red() {
    let (mut h, ids) = setup();
    let opacity = ids.driven.iter().filter(|c| c.kind == Kind::Scalar).copied().collect::<Vec<_>>();
    for c in &opacity {
        set_expression(&mut h, &ids, c.uid, &json!({"expression": "value"}));
    }
    h.run_steps(3);
    for theme in [ThemeKind::Dark, ThemeKind::Light] {
        set_theme(&mut h, theme);
        let t = h.state().tokens;
        for c in &opacity {
            for panel in c.panels {
                let area = value_area(&h, panel, *c);
                hover(&mut h, area.center());
                let at = h.ctx.input(|i| i.pointer.hover_pos());
                assert!(at.is_some_and(|p| area.contains(p)), "{theme:?} {panel}: the pointer is over the value");
                assert_value(&h, panel, *c, t.expr_text, &format!("{theme:?} hovered"));
            }
        }
        // An ordinary value does take the hover accent.
        let area = value_area(&h, TIMELINE, ids.scale);
        let x = rect_of(&h, &format!("{TIMELINE}.{}.value.0", ids.scale.uid)).center();
        hover(&mut h, x);
        let shown = texts(&h, area);
        assert!(shown.iter().any(|(_, c)| *c == t.accent_text_hover), "{theme:?} an ordinary hovered value: {shown:?}");
        hover(&mut h, pos2(5.0, 5.0));
    }
}

/// Dragging (scrubbing) an expression-driven value keeps it red while the drag is on, in the
/// Timeline and Effect Controls.
#[test]
fn a_dragged_expression_value_stays_red() {
    let (mut h, ids) = setup();
    let opacity = ids.driven.iter().filter(|c| c.kind == Kind::Scalar).copied().collect::<Vec<_>>();
    for c in &opacity {
        set_expression(&mut h, &ids, c.uid, &json!({"expression": "value"}));
    }
    h.run_steps(3);
    let t = h.state().tokens;
    for (c, panel) in [(opacity[0], TIMELINE), (opacity[1], EFFECT_CONTROLS)] {
        let at = value_area(&h, panel, c).center();
        h.input_mut().events.push(Event::PointerMoved(at));
        h.step();
        h.input_mut().events.push(Event::PointerButton { pos: at, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
        h.step();
        for k in 1..=4 {
            h.input_mut().events.push(Event::PointerMoved(at + vec2(3.0 * k as f32, 0.0)));
            h.step();
        }
        assert!(h.ctx.dragged_id().is_some(), "{panel}: a drag is on");
        assert_value(&h, panel, c, t.expr_text, &format!("{panel} dragged"));
        let end = at + vec2(12.0, 0.0);
        h.input_mut().events.push(Event::PointerButton { pos: end, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
        h.run_steps(3);
        hover(&mut h, pos2(5.0, 5.0));
    }
}

/// Separate Dimensions: X Position and Y Position are separate scalars, so an expression on X Position
/// turns only X red, in the Timeline and Properties panel and both themes; Y Position stays blue.
#[test]
fn separated_position_colours_each_dimension_on_its_own() {
    let (mut h, ids) = setup();
    h.state_mut().session.execute("prop.separateDimensions", json!({"layer": ids.layer, "value": true})).unwrap();
    let uid = |h: &Harness<'_, EffectcraftApp>, path: &str| {
        let s = &h.state().session;
        s.active_comp().unwrap().layer(LayerId(ids.layer)).unwrap().props.prop(path).unwrap_or_else(|| panic!("no {path}")).uid
    };
    const LAYER: &[&str] = &[TIMELINE, PROPERTIES];
    let x = Checked { uid: uid(&h, "transform/positionX"), kind: Kind::Scalar, panels: LAYER };
    let y = Checked { uid: uid(&h, "transform/positionY"), kind: Kind::Scalar, panels: LAYER };
    set_expression(&mut h, &ids, x.uid, &json!({"expression": "value"}));
    h.run_steps(3);
    for theme in [ThemeKind::Dark, ThemeKind::Light] {
        set_theme(&mut h, theme);
        let t = h.state().tokens;
        assert_all(&h, &[x], t.expr_text, &format!("{theme:?} X Position (expression)"));
        assert_all(&h, &[y], t.hot_text, &format!("{theme:?} Y Position (none)"));
    }
}
