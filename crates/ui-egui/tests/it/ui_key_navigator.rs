//! The keyframe navigator (previous key, add or remove a key, next key) beside an animated
//! property, in the Properties panel and the Timeline: each of its three controls is a full
//! pointer target (accessibility.md: at least 24 by 24 points, or as tall as a shorter row), and
//! nothing in the row overlaps, at the default width and the narrowest one, with long names; a
//! narrow Timeline with the (wider) Keys column shown still scrolls its last columns into view.

use effectcraft_engine::Session;
use effectcraft_ui_egui::EffectcraftApp;
use effectcraft_ui_egui::dock::PanelKind;
use egui::{Event, Key, Modifiers, Rect, pos2, vec2};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use serde_json::json;

/// The smallest target accessibility.md (WCAG 2.5.8) asks for, in points.
const TARGET: f32 = 24.0;

/// A 3D solid whose Anchor Point, Position, Scale, Orientation, X Rotation and Rotation are
/// animated (the long names among them), with Y Rotation and Opacity left on their stopwatches.
fn session() -> (Session, u64) {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Keys", "width": 320, "height": 180, "duration": 4})).unwrap();
    let lid = s.execute("layer.newSolid", json!({"name": "Plate", "color": "#406080"})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.setSwitch", json!({"layers": [lid], "switch": "threeD", "value": true})).unwrap();
    for p in ["anchor", "position", "scale", "orientation", "rotationX", "rotation"] {
        s.execute("prop.addKey", json!({"layer": lid, "path": format!("transform/{p}"), "time": 1.0})).unwrap();
    }
    s.execute("layer.select", json!({"layers": [lid]})).unwrap();
    (s, lid)
}

fn harness(s: Session, size: egui::Vec2) -> Harness<'static, EffectcraftApp> {
    let mut h =
        Harness::builder().with_size(size).with_context_setup(effectcraft_ui_egui::framework::install_headless).build_eframe(|_| EffectcraftApp::new(s));
    h.run_steps(4);
    h
}

fn uids(h: &Harness<'_, EffectcraftApp>) -> Vec<(u64, String)> {
    h.state().session.active_comp().unwrap().layers[0].transform().unwrap().props().map(|p| (p.uid, p.name.clone())).collect()
}

fn rect(h: &Harness<'_, EffectcraftApp>, id: &str) -> Option<Rect> {
    h.state().auto.find(id).map(|e| Rect::from_min_size(pos2(e.rect[0], e.rect[1]), vec2(e.rect[2], e.rect[3])))
}

fn overlap(a: Rect, b: Rect) -> bool {
    a.intersect(b).is_positive()
}

/// The three navigator cells are full targets (24 wide, as tall as the row up to 24), side by
/// side in order and inside `within` (x only).
fn assert_full_targets(cells: [Rect; 3], row_h: f32, within: (f32, f32), what: &str) {
    for c in cells {
        assert!(c.width() >= TARGET && c.height() >= row_h.min(TARGET), "{what}: a navigator cell is a full target: {c:?} in a {row_h} pt row");
        assert!(c.min.x >= within.0 && c.max.x <= within.1, "{what}: the navigator stays inside {within:?}: {c:?}");
    }
    assert!(cells[0].max.x <= cells[1].min.x && cells[1].max.x <= cells[2].min.x, "{what}: previous, key and next sit side by side: {cells:?}");
}

/// Every Properties transform row: full navigator targets clear of each other, of the name and of
/// the values (also between rows); the stopwatch where the diamond goes; the names line up and
/// never run into the values.
fn check_properties(h: &Harness<'_, EffectcraftApp>, what: &str) {
    let panel = rect(h, &format!("panel.{}", PanelKind::Properties.id())).expect("the Properties panel shows");
    let (mut controls, mut names, mut diamonds, mut stopwatches) = (vec![], vec![], vec![], vec![]);
    for (uid, name) in uids(h) {
        let base = format!("properties.prop.{uid}");
        let Some(label) = rect(h, &format!("{base}.label")) else { continue };
        let at = |part: &str| rect(h, &format!("{base}.{part}"));
        if let (Some(prev), Some(key), Some(next)) = (at("prevKey"), at("keyKey"), at("nextKey")) {
            assert_full_targets([prev, key, next], label.height(), (panel.min.x, label.min.x), &format!("{what}, {name}"));
            controls.extend([prev, key, next]);
            diamonds.push(key);
        } else {
            stopwatches.push(at("stopwatch").unwrap_or_else(|| panic!("{what}: {name} has a navigator or a stopwatch")));
        }
        controls.push(label);
        let values: Vec<Rect> = ["value", "value.0", "value.1", "value.2", "revolutions", "constrain"].iter().filter_map(|p| at(p)).collect();
        assert!(!values.is_empty(), "{what}: {name} shows its value");
        controls.extend(values);
        names.push((name, label, at("name").expect("the name is drawn")));
    }
    assert!(diamonds.len() >= 6 && stopwatches.len() >= 2, "{what}: animated and stopwatch rows are both checked");
    for (i, a) in controls.iter().enumerate() {
        for b in &controls[i + 1..] {
            assert!(!overlap(*a, *b), "{what}: controls overlap: {a:?} and {b:?}");
        }
    }
    let x = names[0].2.min.x;
    for (name, label, text) in &names {
        assert!((text.min.x - x).abs() < 0.5, "{what}: {name} lines up with the other names");
        for c in controls.iter().filter(|c| *c != label) {
            assert!(!overlap(*text, *c), "{what}: the name {name} {text:?} runs into {c:?}");
        }
    }
    for sw in stopwatches {
        assert!(diamonds.iter().all(|d| d.min.x <= sw.center().x && sw.center().x <= d.max.x), "{what}: the stopwatch {sw:?} sits where the diamond goes");
    }
}

#[test]
fn the_properties_key_navigator_has_full_targets_clear_of_the_names_and_values() {
    let h = harness(session().0, vec2(1600.0, 1000.0));
    check_properties(&h, "default workspace");
    // The narrowest layout: the panel is too narrow for the values to start half way across, so
    // they start at their minimum and the long names would reach them.
    let mut h = harness(session().0, vec2(280.0, 700.0));
    h.state_mut().toggle_maximize(PanelKind::Properties);
    h.run_steps(4);
    check_properties(&h, "narrow panel");
}

/// The Position row's navigator cells in the Timeline.
fn timeline_cells(h: &Harness<'_, EffectcraftApp>, uid: u64) -> [Rect; 3] {
    ["prevKey", "addKey", "nextKey"].map(|p| rect(h, &format!("timeline.prop.{uid}.{p}")).unwrap_or_else(|| panic!("no timeline.prop.{uid}.{p}")))
}

fn reveal(h: &mut Harness<'_, EffectcraftApp>, lid: u64) {
    let props: Vec<_> = uids(h).iter().map(|(uid, _)| json!({"layer": lid, "prop": uid})).collect();
    let ctx = h.ctx.clone();
    effectcraft_ui_egui::menus::frontend(h.state_mut(), &ctx, "timeline.revealProps", json!({"props": props})).unwrap();
    h.run_steps(4);
}

#[test]
fn the_timeline_key_navigator_has_full_targets_inside_its_column() {
    let (s, lid) = session();
    let mut h = harness(s, vec2(1600.0, 1000.0));
    reveal(&mut h, lid);
    let rows: Vec<u64> = uids(&h).into_iter().map(|(uid, _)| uid).filter(|uid| rect(&h, &format!("timeline.prop.{uid}.addKey")).is_some()).collect();
    assert!(rows.len() >= 6, "the animated rows show");
    // In the A/V Features column (the default), then in the Keys column.
    for column in ["av", "keys"] {
        if column == "keys" {
            let ctx = h.ctx.clone();
            effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "timeline.column", json!({"column": "keys"})).unwrap();
            h.run_steps(4);
        }
        let header = rect(&h, &format!("timeline.header.{column}")).expect("the column shows");
        let mut all = vec![];
        for uid in &rows {
            let row = rect(&h, &format!("timeline.prop.{uid}.row")).expect("the row shows");
            let cells = timeline_cells(&h, *uid);
            assert_full_targets(cells, row.height(), (header.min.x, header.max.x), column);
            all.extend(cells);
        }
        for (i, a) in all.iter().enumerate() {
            assert!(all[i + 1..].iter().all(|b| !overlap(*a, *b)), "{column}: navigator cells of neighbouring rows overlap: {a:?}");
        }
    }
}

fn focused(h: &Harness<'_, EffectcraftApp>) -> String {
    h.root().children_recursive().find(|n| n.is_focused()).and_then(|n| n.accesskit_node().label()).unwrap_or_default()
}

#[test]
fn tab_walks_the_timeline_key_navigator_from_left_to_right() {
    let (s, lid) = session();
    let mut h = harness(s, vec2(1600.0, 1000.0));
    reveal(&mut h, lid);
    h.get_by_label("Previous keyframe: Position (Plate)").focus();
    h.run_steps(3);
    assert_eq!(focused(&h), "Previous keyframe: Position (Plate)");
    let mut order = vec![];
    for _ in 0..2 {
        for pressed in [true, false] {
            h.input_mut().events.push(Event::Key { key: Key::Tab, physical_key: None, pressed, repeat: false, modifiers: Modifiers::NONE });
            h.step();
        }
        h.run_steps(2);
        order.push(focused(&h));
    }
    assert_eq!(order, ["Add or remove keyframe: Position (Plate)", "Next keyframe: Position (Plate)"], "Tab goes previous, key, next");
}

/// A Timeline maximized in a window `width` wide, with the Modes, In and Out columns on and Keys
/// shown or hidden.
fn timeline_with_columns(width: f32, keys: bool) -> Harness<'static, EffectcraftApp> {
    let mut h = harness(session().0, vec2(width, 700.0));
    h.state_mut().toggle_maximize(PanelKind::Timeline);
    let ctx = h.ctx.clone();
    for (column, visible) in [("keys", keys), ("modes", true), ("in", true), ("out", true)] {
        effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "timeline.column", json!({"column": column, "visible": visible})).unwrap();
    }
    h.run_steps(4);
    h
}

fn header(h: &Harness<'_, EffectcraftApp>, column: &str) -> Rect {
    rect(h, &format!("timeline.header.{column}")).unwrap_or_else(|| panic!("the {column} column shows"))
}

#[test]
fn a_narrow_timeline_with_keys_shown_scrolls_its_last_columns_into_the_panel() {
    let name_w = header(&timeline_with_columns(1600.0, true), "name").width();
    let mut out_ends = vec![];
    for keys in [false, true] {
        let mut h = timeline_with_columns(640.0, keys);
        let panel = rect(&h, &format!("panel.{}", PanelKind::Timeline.id())).expect("the Timeline panel shows");
        let outline = rect(&h, "timeline.header").expect("the column headers show");
        assert!(header(&h, "out").max.x > panel.max.x, "keys {keys}: the columns are wider than the panel");
        assert!(header(&h, "name").width() >= name_w - 0.5, "keys {keys}: the name column is as wide as in a wide Timeline");
        // Scrolled as far right as the outline goes.
        h.state_mut().ui.timeline.outline_scroll = f32::MAX;
        h.run_steps(4);
        for column in ["modes", "in", "out"] {
            let r = header(&h, column);
            assert!(
                r.max.x <= outline.max.x + 0.5 && outline.max.x <= panel.max.x,
                "keys {keys}: {column} {r:?} ends inside the outline {outline:?} and the panel {panel:?}"
            );
        }
        let out = header(&h, "out");
        assert!(out.min.x >= panel.min.x, "keys {keys}: the last column is all in view: {out:?}");
        out_ends.push(out.max.x);
    }
    assert!(out_ends[1] <= out_ends[0] + 0.5, "showing Keys does not push the last column further out: {out_ends:?}");
}

/// Everything painted wholly inside `cell`.
fn painted_in(h: &Harness<'_, EffectcraftApp>, cell: Rect) -> Vec<String> {
    fn walk(s: &egui::Shape, cell: Rect, out: &mut Vec<String>) {
        match s {
            egui::Shape::Vec(v) => v.iter().for_each(|s| walk(s, cell, out)),
            egui::Shape::Noop => {}
            s if cell.expand(0.5).contains_rect(s.visual_bounding_rect()) => out.push(format!("{s:?}")),
            _ => {}
        }
    }
    let mut out = vec![];
    h.output().shapes.iter().for_each(|c| walk(&c.shape, cell, &mut out));
    out
}

/// What is painted in the control `id` with the pointer away from it, then on it.
fn away_and_over(h: &mut Harness<'_, EffectcraftApp>, id: &str) -> (Vec<String>, Vec<String>) {
    let cell = rect(h, id).unwrap_or_else(|| panic!("no {id}"));
    h.input_mut().events.push(Event::PointerMoved(pos2(2.0, 2.0)));
    h.run_steps(3);
    let away = painted_in(h, cell);
    h.input_mut().events.push(Event::PointerMoved(cell.center()));
    h.run_steps(3);
    let over = painted_in(h, cell);
    assert!(!away.is_empty() && !over.is_empty(), "{id}: the mark is painted inside its cell");
    (away, over)
}

/// The diamond shows the pointer is on it in both panels, empty (off a key) and filled (on one).
/// Breaks if a diamond is painted in a colour that does not follow `hovered()`, as the Properties
/// panel's filled diamond was.
#[test]
fn the_key_diamond_changes_under_the_pointer_on_and_off_a_key() {
    let (s, lid) = session();
    let mut h = harness(s, vec2(1600.0, 1000.0));
    reveal(&mut h, lid);
    let uid = uids(&h).into_iter().find(|(_, n)| n == "Position").expect("Position shows").0;
    let mut still = vec![];
    let mut looks = vec![];
    for (time, state) in [(0.0, "off a key"), (1.0, "on a key")] {
        h.state_mut().session.execute("time.set", json!({"time": time})).unwrap();
        h.run_steps(4);
        for id in [format!("properties.prop.{uid}.keyKey"), format!("timeline.prop.{uid}.addKey")] {
            let (away, over) = away_and_over(&mut h, &id);
            if away == over {
                still.push(format!("{state}: {id}"));
            }
            looks.push(away);
        }
    }
    assert!(still.is_empty(), "the diamond changes under the pointer; these did not: {still:?}");
    // The two times really show the two states: each panel's diamond looks different on a key.
    assert!(looks[0] != looks[2] && looks[1] != looks[3], "the diamond on a key differs from the one off a key");
}

/// In a narrow Properties panel a name cut short with "…" shows whole on hover at its start and
/// at its painted end (where the "…" is). Breaks if the hover area stops short of the room a cut
/// name may paint in, as it did on rows other than Scale.
#[test]
fn a_cut_property_name_shows_whole_on_hover_up_to_its_painted_end() {
    let mut h = harness(session().0, vec2(280.0, 700.0));
    h.state_mut().toggle_maximize(PanelKind::Properties);
    h.run_steps(4);
    let mut checked = vec![];
    for (uid, name) in uids(&h) {
        let (Some(label), Some(painted)) = (rect(&h, &format!("properties.prop.{uid}.label")), rect(&h, &format!("properties.prop.{uid}.name"))) else {
            continue;
        };
        let whole = h.ctx.fonts_mut(|f| f.layout_no_wrap(name.clone(), effectcraft_ui_egui::theme::Tokens::ui(12.0), egui::Color32::WHITE).size().x);
        if painted.width() >= whole - 0.5 {
            continue; // not cut
        }
        let before = h.query_all_by_label(&name).count();
        for (x, part) in [(painted.min.x + 1.0, "start"), (painted.max.x - 1.0, "end")] {
            h.event(Event::PointerMoved(pos2(x, painted.center().y)));
            h.run_steps(60);
            assert!(
                h.query_all_by_label(&name).count() > before,
                "{name}: hovering the {part} of the cut name at {painted:?} (label {label:?}) shows it whole"
            );
            h.event(Event::PointerMoved(pos2(2.0, 2.0)));
            h.run_steps(5);
        }
        checked.push(name);
    }
    assert!(checked.contains(&"Anchor Point".to_string()), "Anchor Point is cut in a narrow panel: {checked:?}");
}

/// A key made at frame 1 of a 30 fps comp, with the comp then at 24 fps and the time at its frame 1:
/// the key is within half a frame of the time but not on it. The Properties diamond reads as the
/// Timeline's and says "on a key" only when pressing it removes one (`prop.toggleKey` looks for a
/// key at exactly the current layer time). Breaks if the Properties panel decides "on a key" with
/// a tolerance the command does not use.
#[test]
fn the_properties_diamond_is_pressed_only_when_pressing_it_removes_a_key() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Keys", "width": 320, "height": 180, "duration": 4, "frameRate": 30})).unwrap();
    let lid = s.execute("layer.newSolid", json!({"name": "Plate", "color": "#406080"})).unwrap()["layer"].as_u64().unwrap();
    s.execute("prop.addKey", json!({"layer": lid, "path": "transform/position", "time": 1.0 / 30.0})).unwrap();
    s.execute("comp.settings", json!({"frameRate": 24})).unwrap();
    s.execute("time.set", json!({"time": 1.0 / 24.0})).unwrap();
    s.execute("layer.select", json!({"layers": [lid]})).unwrap();
    let mut h = harness(s, vec2(1600.0, 1000.0));
    reveal(&mut h, lid);
    let uid = uids(&h).into_iter().find(|(_, n)| n == "Position").expect("Position shows").0;
    let pressed = |h: &Harness<'_, EffectcraftApp>, label: &str| h.get_by_label(label).accesskit_node().toggled() == Some(egui::accesskit::Toggled::True);
    let in_properties = pressed(&h, "Add or remove keyframe: Position");
    let in_timeline = pressed(&h, "Add or remove keyframe: Position (Plate)");
    let keys = |h: &Harness<'_, EffectcraftApp>| {
        h.state().session.active_comp().unwrap().layers[0].transform().unwrap().props().find(|p| p.uid == uid).map_or(0, |p| p.keys.len())
    };
    let before = keys(&h);
    let cell = rect(&h, &format!("properties.prop.{uid}.keyKey")).expect("the Properties diamond shows");
    h.input_mut().events.push(Event::PointerMoved(cell.center()));
    h.input_mut().events.push(Event::PointerButton { pos: cell.center(), button: egui::PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
    h.step();
    h.input_mut().events.push(Event::PointerButton { pos: cell.center(), button: egui::PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
    h.run_steps(4);
    let after = keys(&h);
    assert_ne!(before, after, "pressing the Properties diamond adds or removes a key");
    assert_eq!(
        in_properties,
        after < before,
        "the Properties diamond is pressed ({in_properties}) only when pressing it removes a key ({before} -> {after} keys)"
    );
    assert_eq!(in_properties, in_timeline, "the Properties and Timeline diamonds agree");
}
