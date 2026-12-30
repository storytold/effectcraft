//! The Character panel's OpenType and font menus: an OpenType feature or stylistic set the font lacks reads in the
//! faint ink, and the feature rows' labels align consistently inside their rows. The font menu marks its current font
//! row with a plate without painting a check mark over the font's name. Measured on the shapes the frame paints.

use effectcraft_engine::{Session, commands::text_edit::layer_doc, project::LayerId};
use effectcraft_ui_egui::theme::ThemeKind;
use effectcraft_ui_egui::{EffectcraftApp, dock::PanelKind};
use egui::{Event, Modifiers, PointerButton, Pos2, Rect, pos2, vec2};
use egui_kittest::Harness;
use serde_json::json;

fn rect(h: &Harness<'_, EffectcraftApp>, id: &str) -> Rect {
    let e = h.state().auto.find(id).unwrap_or_else(|| panic!("{id} is drawn"));
    Rect::from_min_size(pos2(e.rect[0], e.rect[1]), vec2(e.rect[2], e.rect[3]))
}

fn click(h: &mut Harness<'_, EffectcraftApp>, pos: Pos2) {
    h.event(Event::PointerMoved(pos));
    h.step();
    for pressed in [true, false] {
        h.event(Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE });
        h.step();
    }
    h.run_steps(3);
}

/// A Character panel on one text layer, selected, in the Text workspace.
fn text_layer() -> (Harness<'static, EffectcraftApp>, u64) {
    let mut s = Session::default();
    s.execute("comp.new", json!({"width": 320, "height": 180, "duration": 2})).unwrap();
    let layer = s.execute("layer.newText", json!({"text": "Title", "size": 60})).unwrap()["layer"].as_u64().unwrap();
    s.state.selected_layers = vec![LayerId(layer)];
    let mut app = EffectcraftApp::new(s);
    app.set_workspace("Text");
    let mut h = Harness::builder().with_size(vec2(1600.0, 1400.0)).with_context_setup(effectcraft_ui_egui::framework::install_headless).build_eframe(|_| app);
    h.state_mut().show_panel(PanelKind::Character);
    h.run_steps(4);
    (h, layer)
}

/// Each non-empty text visible inside `within`: its text, its glyph colour and its left edge. Visible means painted
/// after the last fill that covers all of `within` (the popup's frame, or the row's own fill), so the Character panel's
/// own texts under the popup do not count.
fn texts(h: &Harness<'_, EffectcraftApp>, within: Rect) -> Vec<(String, egui::Color32, f32)> {
    fn walk(shape: &egui::Shape, within: Rect, out: &mut Vec<(String, egui::Color32, f32)>) {
        match shape {
            egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| walk(s, within, out)),
            egui::Shape::Rect(r) if r.fill.a() > 0 && r.rect.expand(0.5).contains_rect(within) => out.clear(),
            egui::Shape::Text(t) if !t.galley.text().trim().is_empty() => {
                let bounds = t.galley.rect.translate(t.pos.to_vec2());
                if within.expand(1.0).contains_rect(bounds) {
                    let vertex = t.galley.rows.iter().flat_map(|r| r.row.visuals.mesh.vertices.iter()).map(|v| v.color).next();
                    let ink = t.override_text_color.or(vertex.filter(|c| *c != egui::Color32::PLACEHOLDER)).unwrap_or(t.fallback_color);
                    out.push((t.galley.text().to_owned(), ink, bounds.min.x));
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    for s in &h.output().shapes {
        walk(&s.shape, within, &mut out);
    }
    out
}

/// The last opaque fill painted under the middle of `within` by a rect about as high as it.
fn fill_under(h: &Harness<'_, EffectcraftApp>, within: Rect) -> Option<egui::Color32> {
    fn walk(shape: &egui::Shape, within: Rect, out: &mut Option<egui::Color32>) {
        match shape {
            egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| walk(s, within, out)),
            egui::Shape::Rect(r)
                if r.fill.a() > 0 && r.rect.contains(within.center()) && (within.height() / 2.0..=within.height() * 1.5).contains(&r.rect.height()) =>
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
    out
}

/// The colour of the last visible edge stroked around the middle of `within` by a rect about as high as it.
fn edge_under(h: &Harness<'_, EffectcraftApp>, within: Rect) -> Option<egui::Color32> {
    fn walk(shape: &egui::Shape, within: Rect, out: &mut Option<egui::Color32>) {
        match shape {
            egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| walk(s, within, out)),
            egui::Shape::Rect(r)
                if r.stroke.width > 0.0
                    && r.stroke.color.a() > 0
                    && r.rect.contains(within.center())
                    && (within.height() / 2.0..=within.height() * 1.5).contains(&r.rect.height()) =>
            {
                *out = Some(r.stroke.color);
            }
            _ => {}
        }
    }
    let mut out = None;
    for s in &h.output().shapes {
        walk(&s.shape, within, &mut out);
    }
    out
}

const FEATURES: [&str; 12] = [
    "ligatures",
    "discretionaryLigatures",
    "contextualAlternates",
    "stylisticAlternates",
    "swash",
    "titling",
    "ordinals",
    "fractions",
    "smallCaps",
    "allSmallCaps",
    "superscript",
    "subscript",
];

#[test]
fn opentype_rows_the_font_lacks_read_faint_and_line_up() {
    let (mut h, layer) = text_layer();
    let at = rect(&h, "character.opentype").center();
    click(&mut h, at);
    let doc = layer_doc(&h.state().session, LayerId(layer)).unwrap();
    let feats = effectcraft_engine::font_features(&doc.font, &doc.style);
    let tokens = h.state().tokens;
    let pad = h.ctx.global_style().spacing.button_padding.x;
    let mut starts = Vec::new();
    let mut faint = 0;
    for key in FEATURES {
        let row = rect(&h, &format!("character.opentype.{key}"));
        let painted = texts(&h, row);
        let [(text, ink, x)] = painted.as_slice() else { panic!("{key}: one label painted in its row, got {painted:?}") };
        // The label names what the font lacks; the menu inks those rows faint, the others in the text ink.
        let lacks = text.ends_with("(not in font)") || text.ends_with("(synthesized)");
        faint += usize::from(lacks);
        let want = if lacks { tokens.text_faint } else { tokens.text };
        assert_eq!(*ink, want, "{key}: \"{text}\" is inked {:?} (faint {:?}, text {:?})", ink, tokens.text_faint, tokens.text);
        // egui's selectable label: the text starts the button padding in from its row.
        assert!((x - (row.min.x + pad)).abs() <= 1.0, "{key}: \"{text}\" starts at {x}, {pad} in from its row at {}", row.min.x);
        starts.push(*x);
    }
    assert!(faint > 0, "the fixture font lacks some of the features (else this test proves nothing): {feats:?}");
    // The Figures rows: egui's selectable labels in the text ink, selected or not, in the same column.
    for key in ["default", "tabularLining", "proportionalOldstyle", "proportionalLining", "tabularOldstyle"] {
        let row = rect(&h, &format!("character.opentype.figures.{key}"));
        let painted = texts(&h, row);
        let [(text, ink, x)] = painted.as_slice() else { panic!("figures {key}: one label painted in its row, got {painted:?}") };
        assert_eq!(*ink, tokens.text, "figures {key}: \"{text}\" is inked {ink:?} (text {:?})", tokens.text);
        assert!((x - (row.min.x + pad)).abs() <= 1.0, "figures {key}: \"{text}\" starts at {x}, {pad} in from its row at {}", row.min.x);
        starts.push(*x);
    }
    let (low, high) = starts.iter().fold((f32::MAX, f32::MIN), |(l, u), x| (l.min(*x), u.max(*x)));
    assert!(high - low <= 0.5, "the feature and figure labels start in one column: {starts:?}");
    // Stylistic sets: a set the font lacks reads faint unless it is on.
    let mut lacking = 0;
    for n in 1..=20u32 {
        let key = format!("ss{n:02}");
        let cell = rect(&h, &format!("character.opentype.{key}"));
        let painted = texts(&h, cell);
        let [(text, ink, _)] = painted.as_slice() else { panic!("{key}: one number painted in its cell, got {painted:?}") };
        assert_eq!(text, &n.to_string());
        let on = doc.opentype.stylistic_set(n);
        let avail = feats.contains(&key);
        lacking += usize::from(!avail && !on);
        let want = if avail || on { tokens.text } else { tokens.text_faint };
        assert_eq!(*ink, want, "{key}: inked {ink:?} (available {avail}, on {on})");
    }
    assert!(lacking > 0, "the fixture font lacks some stylistic sets: {feats:?}");
}

#[test]
fn the_font_menu_marks_its_row_with_a_plate_and_nothing_over_the_name() {
    let (mut h, layer) = text_layer();
    let at = rect(&h, "character.font").center();
    click(&mut h, at);
    // Let the font list's initial scroll-to-selected settle into the automation snapshot on hosts with many system fonts.
    h.run_steps(2);
    let current = layer_doc(&h.state().session, LayerId(layer)).unwrap().font;
    let rows: Vec<String> =
        h.state().auto.query("character.font.option.").iter().filter_map(|e| e.id.strip_prefix("character.font.option.").map(str::to_owned)).collect();
    assert!(rows.len() >= 2, "the font menu lists fonts: {rows:?}");
    assert!(rows.contains(&current), "the current font {current} is listed: {rows:?}");
    let other = rows.iter().find(|f| **f != current).unwrap().clone();
    let (mine, theirs) = (rect(&h, &format!("character.font.option.{current}")), rect(&h, &format!("character.font.option.{other}")));
    // egui's selectable button filled the keyboard row (the current font as the menu opens) with the selection.
    let plate = fill_under(&h, mine).unwrap_or_else(|| panic!("the {current} row is filled"));
    let rest = fill_under(&h, theirs);
    assert_ne!(Some(plate), rest, "the {current} row is filled apart from the {other} row");
    // The row's name, and nothing else, in the name's part of the row (the preview sits at its right end).
    let name = Rect::from_min_max(mine.min, pos2(mine.min.x + 60.0, mine.max.y));
    let painted = texts(&h, name);
    assert!(
        painted.iter().all(|(text, _, _)| text == &current || current.starts_with(text.as_str())),
        "only the name is painted at the row's start: {painted:?}"
    );
    // Check visible path/line marks painted over the name (after the popup/row fill, so Character
    // panel icons underneath the opaque popup do not count, while nested `Shape::Vec` marks do).
    fn visible_marks(shape: &egui::Shape, within: Rect, count: &mut usize) {
        match shape {
            egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| visible_marks(s, within, count)),
            egui::Shape::Rect(r) if r.fill.a() > 0 && r.rect.expand(0.5).contains_rect(within) => *count = 0,
            egui::Shape::Path(_) | egui::Shape::LineSegment { .. } if within.intersects(shape.visual_bounding_rect()) => *count += 1,
            _ => {}
        }
    }
    let mut marks = 0;
    for s in &h.output().shapes {
        visible_marks(&s.shape, name, &mut marks);
    }
    assert_eq!(marks, 0, "no mark is painted over the {current} name");
}

/// The current font's row keeps its resting plate fill under the pointer and while pressed, in both themes, without
/// switching to a darker hover fill that loses label contrast. Its border stays unchanged under the pointer and shows
/// an active press border while pressed.
#[test]
fn the_font_menus_current_row_keeps_its_plate_under_the_pointer() {
    for (kind, name) in [(ThemeKind::Dark, "dark"), (ThemeKind::Light, "light")] {
        let (mut h, layer) = text_layer();
        let ctx = h.ctx.clone();
        h.state_mut().set_theme(&ctx, kind);
        h.run_steps(3);
        let at = rect(&h, "character.font").center();
        click(&mut h, at);
        let current = layer_doc(&h.state().session, LayerId(layer)).unwrap().font;
        let mine = rect(&h, &format!("character.font.option.{current}"));
        let plate = fill_under(&h, mine).unwrap_or_else(|| panic!("{name}: the {current} row is filled"));
        let edge = edge_under(&h, mine);
        h.event(Event::PointerMoved(mine.center()));
        h.run_steps(8);
        assert_eq!(fill_under(&h, mine), Some(plate), "{name}: the {current} row keeps its plate under the pointer");
        assert_eq!(edge_under(&h, mine), edge, "{name}: the {current} row keeps its edge under the pointer");
        h.event(Event::PointerButton { pos: mine.center(), button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
        h.run_steps(4);
        assert_eq!(fill_under(&h, mine), Some(plate), "{name}: the {current} row keeps its plate while pressed");
        assert_ne!(edge_under(&h, mine), edge, "{name}: the {current} row shows the press on its edge");
    }
}
