//! R44 parity tests (batch 41 draft, batch 45 v2). A Picker's open list shows its entries' labels in one column and marks
//! the current entry with a fill, as egui's ComboBox + selectable_value did (A: upstream 4d57c38aa7, measured in
//! scratch-b41/picker-rows.txt). New Light's Light Type list, current entry Spot. v2 adds the second test: the list's
//! entries lie in its popup's frame, and a click on one picks it and closes the list (batch 45 probe v3 found a draft whose
//! popup was sized from an empty body, 14 pt high, with its rows outside it and unclickable).

use effectcraft_engine::Session;
use effectcraft_ui_egui::EffectcraftApp;
use effectcraft_ui_egui::theme::ThemeKind;
use egui::{Event, Key, Modifiers, Pos2, Rect, pos2, vec2};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use serde_json::json;

fn rect(h: &Harness<'_, EffectcraftApp>, id: &str) -> Rect {
    let e = h.state().auto.find(id).unwrap_or_else(|| panic!("{id} is drawn"));
    Rect::from_min_size(pos2(e.rect[0], e.rect[1]), vec2(e.rect[2], e.rect[3]))
}

fn click(h: &mut Harness<'_, EffectcraftApp>, at: Pos2) {
    for pressed in [true, false] {
        h.input_mut().events.push(Event::PointerMoved(at));
        h.step();
        h.input_mut().events.push(Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() });
        h.step();
    }
    h.run_steps(2);
}

/// Each non-empty text painted inside `within`, with its left edge.
fn texts(h: &Harness<'_, EffectcraftApp>, within: Rect) -> Vec<(String, f32)> {
    fn walk(shape: &egui::Shape, within: Rect, out: &mut Vec<(String, f32)>) {
        match shape {
            egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| walk(s, within, out)),
            egui::Shape::Text(t) if !t.galley.text().trim().is_empty() => {
                let bounds = t.galley.rect.translate(t.pos.to_vec2());
                if within.expand(1.0).contains_rect(bounds) {
                    out.push((t.galley.text().to_owned(), bounds.min.x));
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

#[test]
fn a_picker_list_fills_its_current_entry_and_keeps_its_labels_in_one_column() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Picker", "width": 640, "height": 360, "duration": 4})).unwrap();
    let mut h = Harness::builder()
        .with_size(vec2(1440.0, 900.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(s));
    h.run_steps(3);
    let ctx = h.ctx.clone();
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "layer.newLight", json!({})).unwrap();
    h.run_steps(5);
    let at = rect(&h, "dialog.light.type").center();
    click(&mut h, at);
    h.run_steps(2);
    // Light Type's entries (LightKind::ALL); the dialog opens on Spot (entry 1) on both sides (scratch-b41/pk-*-dark).
    let entries: Vec<Rect> = (0..5).map(|i| rect(&h, &format!("dialog.light.typeItem.{i}"))).collect();
    let mut starts = Vec::new();
    for (i, entry) in entries.iter().enumerate() {
        let painted = texts(&h, *entry);
        let [(text, x)] = painted.as_slice() else { panic!("entry {i}: one label and no other text, got {painted:?}") };
        starts.push((text.clone(), *x));
    }
    let (low, high) = starts.iter().fold((f32::MAX, f32::MIN), |(l, u), (_, x)| (l.min(*x), u.max(*x)));
    assert!(high - low <= 1.0, "the entries' labels start in one column: {starts:?}");
    let current = fill_under(&h, entries[1]).expect("the current entry (Spot) is filled");
    for i in [0, 2, 3, 4] {
        assert_ne!(fill_under(&h, entries[i]), Some(current), "entry {i} is not filled as the current one is");
    }
}

/// The tightest opaque rect painted around `within` (a popup's frame, or a surface in it).
fn frame_around(h: &Harness<'_, EffectcraftApp>, within: Rect) -> Option<Rect> {
    fn walk(shape: &egui::Shape, within: Rect, out: &mut Option<Rect>) {
        match shape {
            egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| walk(s, within, out)),
            egui::Shape::Rect(r) if r.fill.a() == 255 && r.rect.expand(1.0).contains_rect(within) && out.is_none_or(|o| r.rect.area() < o.area()) => {
                *out = Some(r.rect);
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

#[test]
fn a_picker_list_lies_in_its_popup_and_a_click_on_an_entry_picks_it() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Picker", "width": 640, "height": 360, "duration": 4})).unwrap();
    let mut h = Harness::builder()
        .with_size(vec2(1440.0, 900.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(s));
    h.run_steps(3);
    let ctx = h.ctx.clone();
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "layer.newLight", json!({})).unwrap();
    h.run_steps(5);
    let combo = rect(&h, "dialog.light.type");
    let shown: Vec<String> = texts(&h, combo).into_iter().map(|(t, _)| t).collect();
    assert_eq!(shown, ["Spot"], "the Light Type picker shows Spot before the pick");
    click(&mut h, combo.center());
    h.run_steps(2);
    let entries: Vec<Rect> = (0..5).map(|i| rect(&h, &format!("dialog.light.typeItem.{i}"))).collect();
    let all = entries.iter().fold(Rect::NOTHING, |u, r| u.union(*r));
    assert!(all.height() >= 5.0 * 14.0, "the five entries have their rows' height: {entries:?}");
    let frame = frame_around(&h, all).expect("an opaque frame is painted around the entries");
    assert!(frame.height() <= all.height() + 40.0, "the entries' frame is the list's popup, not the dialog: frame {frame:?}, entries {all:?}");
    // Point (entry 2) is not the current entry; a click on it picks it, and the list closes.
    click(&mut h, entries[2].center());
    h.run_steps(3);
    let shown: Vec<String> = texts(&h, rect(&h, "dialog.light.type")).into_iter().map(|(t, _)| t).collect();
    assert_eq!(shown, ["Point"], "the click on Point picked it");
    assert!(h.state().auto.find("dialog.light.typeItem.2").is_none(), "the list closed after the pick");
}

/// v3 (batch 45): the list is as wide as its picker and keeps egui's row pitch. A: the Light Type picker is 100 pt wide, its
/// entries 88 pt wide at a 26 pt pitch (scratch-b44/r44/pk-A-dark replies). A Craft inline menu's least width (size.popup_min,
/// ui-widgets menu/popup.rs:342-348) would make it about twice as wide.
#[test]
fn a_picker_list_is_as_wide_as_its_picker_and_keeps_its_row_pitch() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Picker", "width": 640, "height": 360, "duration": 4})).unwrap();
    let mut h = Harness::builder()
        .with_size(vec2(1440.0, 900.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(s));
    h.run_steps(3);
    let ctx = h.ctx.clone();
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "layer.newLight", json!({})).unwrap();
    h.run_steps(5);
    let combo = rect(&h, "dialog.light.type");
    click(&mut h, combo.center());
    h.run_steps(2);
    let entries: Vec<Rect> = (0..5).map(|i| rect(&h, &format!("dialog.light.typeItem.{i}"))).collect();
    for (i, e) in entries.iter().enumerate() {
        assert!(e.width() <= combo.width(), "entry {i} is no wider than the picker ({} pt): {e:?}", combo.width());
    }
    for pair in entries.windows(2) {
        let pitch = pair[1].min.y - pair[0].min.y;
        assert!((25.0..=27.0).contains(&pitch), "the entries keep egui's 26 pt row pitch: {entries:?}");
    }
}

fn focused(h: &Harness<'_, EffectcraftApp>) -> Option<String> {
    h.root().children_recursive().find(|n| n.is_focused()).map(|n| n.accesskit_node().label().unwrap_or_default())
}

/// v4 (batch 45): the keyboard in an open list, as on A (nm-logs/b45-keys.log, A stage): with Parallel focused, each arrow moves the
/// focus one entry, and Enter picks the focused entry.
#[test]
fn a_picker_list_moves_its_focus_one_entry_per_arrow_and_enter_picks() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Picker", "width": 640, "height": 360, "duration": 4})).unwrap();
    let mut h = Harness::builder()
        .with_size(vec2(1440.0, 900.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(s));
    h.run_steps(3);
    let ctx = h.ctx.clone();
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "layer.newLight", json!({})).unwrap();
    h.run_steps(5);
    let combo = rect(&h, "dialog.light.type");
    click(&mut h, combo.center());
    h.run_steps(2);
    h.get_by_label("Parallel").focus();
    h.run_steps(3);
    assert_eq!(focused(&h).as_deref(), Some("Parallel"));
    for (k, want) in [(Key::ArrowDown, "Spot"), (Key::ArrowDown, "Point"), (Key::ArrowDown, "Ambient"), (Key::ArrowUp, "Point")] {
        crate::support::key(&mut h, k, Modifiers::NONE);
        h.run_steps(1);
        assert_eq!(focused(&h).as_deref(), Some(want), "{k:?} moves the focus one entry");
    }
    crate::support::key(&mut h, Key::Enter, Modifiers::NONE);
    h.run_steps(3);
    let shown: Vec<String> = texts(&h, rect(&h, "dialog.light.type")).into_iter().map(|(t, _)| t).collect();
    assert_eq!(shown, ["Point"], "Enter picked the focused entry");
}

/// v5 (batch 46, R46): the current entry keeps its resting fill under the pointer and while the pointer is pressed on it, in
/// both themes, as egui's selectable value kept `selection.bg_fill` in every state (A). Batch 45's draft4/draft5 plate took
/// Craft's solid accent hover fill there (Light #004885: label contrast 1.72 vs A's 4.54). v6 (batch 47, R46b): its edge does
/// not change under the pointer either, as A's entry paints the same edge at rest and under the pointer. v7: while pressed, A's
/// edge does change (egui's active stroke, white in Dark: nm-logs/b47-fix1b.log), so the entry's edge shows the press there.
#[test]
fn a_picker_lists_current_entry_keeps_its_fill_under_the_pointer() {
    for (kind, name) in [(ThemeKind::Dark, "dark"), (ThemeKind::Light, "light")] {
        let mut s = Session::default();
        s.execute("comp.new", json!({"name": "Picker", "width": 640, "height": 360, "duration": 4})).unwrap();
        let mut h = Harness::builder()
            .with_size(vec2(1440.0, 900.0))
            .with_context_setup(effectcraft_ui_egui::framework::install_headless)
            .build_eframe(|_| EffectcraftApp::new(s));
        h.run_steps(3);
        let ctx = h.ctx.clone();
        h.state_mut().set_theme(&ctx, kind);
        h.run_steps(3);
        effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "layer.newLight", json!({})).unwrap();
        h.run_steps(5);
        let combo = rect(&h, "dialog.light.type");
        click(&mut h, combo.center());
        h.run_steps(2);
        let spot = rect(&h, "dialog.light.typeItem.1");
        let point = rect(&h, "dialog.light.typeItem.2");
        let resting = fill_under(&h, spot).unwrap_or_else(|| panic!("{name}: the current entry (Spot) is filled"));
        let edge = edge_under(&h, spot);
        // An entry that is not current is not filled as the current one is, under the pointer either.
        h.input_mut().events.push(Event::PointerMoved(point.center()));
        h.run_steps(8);
        assert_ne!(fill_under(&h, point), Some(resting), "{name}: a hovered entry that is not current is not filled as the current one");
        assert_eq!(fill_under(&h, spot), Some(resting), "{name}: the current entry keeps its fill while another is hovered");
        h.input_mut().events.push(Event::PointerMoved(spot.center()));
        h.run_steps(8);
        assert_eq!(fill_under(&h, spot), Some(resting), "{name}: the current entry keeps its fill under the pointer");
        assert_eq!(edge_under(&h, spot), edge, "{name}: the current entry keeps its edge under the pointer");
        h.input_mut().events.push(Event::PointerButton {
            pos: spot.center(),
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: Default::default(),
        });
        h.run_steps(4);
        assert_eq!(fill_under(&h, spot), Some(resting), "{name}: the current entry keeps its fill while pressed");
        assert_ne!(edge_under(&h, spot), edge, "{name}: the current entry shows the press on its edge");
    }
}

/// v8 (batch 51 draft, batch 52 gate): Space on a focused entry picks it as Enter does and leaves the list open (A: the probe's "space"
/// step, nm-logs/b51-picker-probe.log, entries 5, shown Point, focus on Point); the first Escape then closes only the list and keeps the
/// pick, the second closes the dialog (A: "escape-after" and "esc-focused" escape-1/2).
#[test]
fn a_picker_lists_space_picks_and_escape_closes_the_list_before_the_dialog() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Picker", "width": 640, "height": 360, "duration": 4})).unwrap();
    let mut h = Harness::builder()
        .with_size(vec2(1440.0, 900.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(s));
    h.run_steps(3);
    let ctx = h.ctx.clone();
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "layer.newLight", json!({})).unwrap();
    h.run_steps(5);
    let combo = rect(&h, "dialog.light.type");
    click(&mut h, combo.center());
    h.run_steps(2);
    h.get_by_label("Parallel").focus();
    h.run_steps(3);
    for _ in 0..2 {
        crate::support::key(&mut h, Key::ArrowDown, Modifiers::NONE);
    }
    assert_eq!(focused(&h).as_deref(), Some("Point"));
    crate::support::key(&mut h, Key::Space, Modifiers::NONE);
    let shown: Vec<String> = texts(&h, rect(&h, "dialog.light.type")).into_iter().map(|(t, _)| t).collect();
    assert_eq!(shown, ["Point"], "Space picked the focused entry");
    assert!(h.state().auto.find("dialog.light.typeItem.2").is_some(), "the list stays open after Space, as egui's ComboBox list did");
    assert_eq!(focused(&h).as_deref(), Some("Point"), "the focus stays on the picked entry");
    crate::support::key(&mut h, Key::Escape, Modifiers::NONE);
    assert!(h.state().auto.find("dialog.light.typeItem.2").is_none(), "the first Escape closes the list");
    assert!(h.state().dialog.is_some(), "the first Escape leaves the dialog open");
    let shown: Vec<String> = texts(&h, rect(&h, "dialog.light.type")).into_iter().map(|(t, _)| t).collect();
    assert_eq!(shown, ["Point"], "closing the list keeps the pick");
    crate::support::key(&mut h, Key::Escape, Modifiers::NONE);
    assert!(h.state().dialog.is_none(), "the second Escape closes the dialog");
}

fn focused_role(h: &Harness<'_, EffectcraftApp>) -> Option<egui::accesskit::Role> {
    h.root().children_recursive().find(|n| n.is_focused()).map(|n| n.accesskit_node().role())
}

/// v9 (batch 52, R52a): the keyboard opens the list from the picker and walks it, as on A (nm-logs/b51-picker-probe2.log, table
/// scratch-b51/picker-probe2-table.txt: on A the first ArrowDown moves the focus from the picker to the first entry, Parallel; on b97fd074
/// it stayed on the picker). Tab reaches the picker, found by its role (A's ComboBox node has no name); Space opens the list and keeps the
/// focus on the picker; ArrowDown moves it into the list and on one entry per arrow (as T4); Enter picks the focused entry.
#[test]
fn a_picker_opened_from_the_keyboard_takes_the_arrows_into_its_list() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Picker", "width": 640, "height": 360, "duration": 4})).unwrap();
    let mut h = Harness::builder()
        .with_size(vec2(1440.0, 900.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(s));
    h.run_steps(3);
    let ctx = h.ctx.clone();
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "layer.newLight", json!({})).unwrap();
    h.run_steps(5);
    for _ in 0..8 {
        if focused_role(&h) == Some(egui::accesskit::Role::ComboBox) {
            break;
        }
        crate::support::key(&mut h, Key::Tab, Modifiers::NONE);
    }
    assert_eq!(focused_role(&h), Some(egui::accesskit::Role::ComboBox), "Tab reaches the Light Type picker");
    assert!(h.state().auto.find("dialog.light.typeItem.0").is_none(), "the list starts closed");
    crate::support::key(&mut h, Key::Space, Modifiers::NONE);
    assert!(h.state().auto.find("dialog.light.typeItem.0").is_some(), "Space opens the list");
    assert_eq!(focused_role(&h), Some(egui::accesskit::Role::ComboBox), "the focus stays on the picker as the list opens");
    crate::support::key(&mut h, Key::ArrowDown, Modifiers::NONE);
    assert_eq!(focused(&h).as_deref(), Some("Parallel"), "ArrowDown moves the focus from the picker to the list's first entry");
    for want in ["Spot", "Point"] {
        crate::support::key(&mut h, Key::ArrowDown, Modifiers::NONE);
        assert_eq!(focused(&h).as_deref(), Some(want), "ArrowDown moves the focus one entry");
    }
    crate::support::key(&mut h, Key::Enter, Modifiers::NONE);
    let shown: Vec<String> = texts(&h, rect(&h, "dialog.light.type")).into_iter().map(|(t, _)| t).collect();
    assert_eq!(shown, ["Point"], "Enter picks the entry the arrows reached");
    assert!(h.state().dialog.is_some(), "picking an entry leaves the dialog open");
}

/// Each non-empty text painted inside `within`, with its painted bounds.
fn painted(h: &Harness<'_, EffectcraftApp>, within: Rect) -> Vec<(String, Rect)> {
    fn walk(shape: &egui::Shape, within: Rect, out: &mut Vec<(String, Rect)>) {
        match shape {
            egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| walk(s, within, out)),
            egui::Shape::Text(t) if !t.galley.text().trim().is_empty() => {
                let bounds = t.galley.rect.translate(t.pos.to_vec2());
                if within.contains_rect(bounds) {
                    out.push((t.galley.text().to_owned(), bounds));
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

/// v10 (batch 53, finding 9): a closed picker sets its value text as egui's ComboBox did, `button_padding.x` in from its left edge,
/// and a picker sized from its value paints the whole value. A (4d57c38a): the text sits at the picker's left edge + button_padding.x
/// (captures scratch-b51/measure-b51.txt: text column A 10, the tight face 4, the untight face 9, in both themes). The Falloff picker
/// has no width and does not truncate, so its width comes from its value: on Inverse Square Clamped a face padded wider than egui's
/// would cut the text. The two pickers share the dialog's value column, so their texts start in one column.
#[test]
fn a_closed_pickers_value_starts_a_button_padding_in_and_a_long_value_shows_whole() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Picker", "width": 640, "height": 360, "duration": 4})).unwrap();
    let mut h = Harness::builder()
        .with_size(vec2(1440.0, 900.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(s));
    h.run_steps(3);
    let ctx = h.ctx.clone();
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "layer.newLight", json!({})).unwrap();
    h.run_steps(5);
    let pad = h.ctx.global_style().spacing.button_padding.x;
    let combo = rect(&h, "dialog.light.type");
    let [(text, value)]: [(String, Rect); 1] =
        painted(&h, combo.expand(1.0)).try_into().unwrap_or_else(|v: Vec<_>| panic!("the picker paints one text, got {v:?}"));
    assert_eq!(text, "Spot", "the Light Type picker shows Spot");
    let inset = value.min.x - combo.min.x;
    eprintln!("light type picker {combo:?}: value text {value:?}, inset {inset}, button_padding.x {pad}");
    // The 1 pt allowance is the residual the untight face measured against A (scratch-b51/measure-b51.txt, 9 vs 10 px).
    assert!((inset - pad).abs() <= 1.0, "the value text starts {inset} pt into the picker; egui's ComboBox set it {pad} pt in");
    // The Falloff picker sits under Light Type in the value column (Spot falls off), showing None.
    let column = Rect::from_min_max(pos2(combo.min.x - 2.0, combo.max.y), pos2(combo.min.x + 420.0, combo.max.y + 260.0));
    let none = painted(&h, column).into_iter().find(|(t, _)| t == "None").map(|(_, r)| r).expect("the Falloff picker shows None");
    click(&mut h, none.center());
    h.run_steps(2);
    let entry = painted(&h, Rect::EVERYTHING)
        .into_iter()
        .find(|(t, _)| t == "Inverse Square Clamped")
        .map(|(_, r)| r)
        .expect("the Falloff list shows Inverse Square Clamped");
    click(&mut h, entry.center());
    h.run_steps(3);
    let shown = painted(&h, column);
    let long = shown.iter().find(|(t, _)| t.starts_with("Inverse")).unwrap_or_else(|| panic!("the Falloff picker shows the pick: {shown:?}"));
    assert_eq!(long.0, "Inverse Square Clamped", "the picker sized from its value shows all of it");
    assert!((long.1.min.x - value.min.x).abs() <= 0.5, "the Falloff value starts in the Light Type value's column: {:?} vs {value:?}", long.1);
}
