//! R53a (batch 57): the arrows on a picker whose list is open move the focus into the list, ArrowDown to its first entry and
//! ArrowUp to its last, whether the list opened below the picker or above it, as egui's ComboBox list did on the original
//! (batch 56 probe, regression scratch-b56/r55a/A.out, at 900, 560, 380 and 360 px). Composition Settings' lowest picker
//! (Renderer, current entry Auto), focused by an AccessKit Focus request (the same path on both sides) and opened with Space;
//! the entry the arrow reached then walks on and Enter picks.

use effectcraft_engine::Session;
use effectcraft_ui_egui::EffectcraftApp;
use egui::accesskit::Role;
use egui::{Key, Modifiers, Rect, pos2, vec2};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use serde_json::json;

const ENTRIES: [&str; 6] = ["Auto", "Full", "Half", "Third", "Quarter", "Custom"];

fn harness(height: f32) -> Harness<'static, EffectcraftApp> {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Edit", "width": 1920, "height": 1080, "frameRate": 30, "duration": 4})).unwrap();
    let mut h = Harness::builder()
        .with_size(vec2(1440.0, height))
        .with_step_dt(1.0 / 60.0)
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(s));
    h.run_steps(3);
    let ctx = h.ctx.clone();
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "comp.settings", json!({})).unwrap();
    h.run_steps(5);
    h
}

fn bounds(n: &egui_kittest::Node<'_>) -> Option<Rect> {
    n.accesskit_node().bounding_box().map(|b| Rect::from_min_max(pos2(b.x0 as f32, b.y0 as f32), pos2(b.x1 as f32, b.y1 as f32)))
}

fn focused(h: &Harness<'_, EffectcraftApp>) -> Option<(String, Option<Rect>)> {
    h.root().children_recursive().find(|n| n.is_focused()).map(|n| (n.accesskit_node().label().unwrap_or_default(), bounds(&n)))
}

/// The Renderer picker: the lowest ComboBox inside the dialog's view, with its value.
fn lowest_picker(h: &Harness<'_, EffectcraftApp>) -> (Rect, String) {
    let e = h.state().auto.find("dialog.comp.view").expect("Composition Settings is open");
    let view = Rect::from_min_size(pos2(e.rect[0], e.rect[1]), vec2(e.rect[2], e.rect[3]));
    h.query_all_by_role(Role::ComboBox)
        .filter_map(|n| bounds(&n).map(|r| (r, n.accesskit_node().value().unwrap_or_default())))
        .filter(|(r, _)| view.contains(r.center()))
        .max_by(|a, b| a.0.max.y.total_cmp(&b.0.max.y))
        .expect("the dialog shows a picker")
}

fn same(a: Rect, b: Rect) -> bool {
    (a.min - b.min).length() < 0.5
}

/// The picker focused and its list opened with Space: the picker's rect and the entries that appeared, top to bottom.
fn open(h: &mut Harness<'_, EffectcraftApp>) -> (Rect, Vec<(String, Rect)>) {
    let (picker, value) = lowest_picker(h);
    assert_eq!(value, "Auto", "the Renderer picker shows Auto");
    h.query_all_by_role(Role::ComboBox).find(|n| bounds(n).is_some_and(|r| same(r, picker))).expect("the picker has a node").focus();
    h.run_steps(2);
    assert!(focused(h).and_then(|f| f.1).is_some_and(|r| same(r, picker)), "the focus request reaches the picker");
    crate::support::key(h, Key::Space, Modifiers::NONE);
    h.run_steps(2);
    let mut entries: Vec<(String, Rect)> = h
        .query_all_by_role(Role::Button)
        .filter_map(|n| bounds(&n).map(|r| (n.accesskit_node().label().unwrap_or_default(), r)))
        .filter(|(label, r)| ENTRIES.contains(&label.as_str()) && (r.left() - picker.left()).abs() < 12.0 && !same(*r, picker))
        .collect();
    entries.sort_by(|a, b| a.1.top().total_cmp(&b.1.top()));
    let labels: Vec<&str> = entries.iter().map(|e| e.0.as_str()).collect();
    assert_eq!(labels, ENTRIES, "Space opens the list with its six entries");
    assert!(focused(h).and_then(|f| f.1).is_some_and(|r| same(r, picker)), "the focus stays on the picker as the list opens");
    (picker, entries)
}

#[test]
fn an_open_picker_list_takes_arrow_up_to_its_last_entry_and_arrow_down_to_its_first_above_or_below() {
    for (height, above) in [(900.0, false), (380.0, true)] {
        for (arrow, entered, walked) in [(Key::ArrowUp, "Custom", "Quarter"), (Key::ArrowDown, "Auto", "Full")] {
            let case = format!("{height} px, {arrow:?}");
            let mut h = harness(height);
            let (picker, entries) = open(&mut h);
            let top = entries.first().expect("entries").1.top();
            let bottom = entries.last().expect("entries").1.bottom();
            if above {
                assert!(bottom <= picker.top() + 0.5, "{case}: the list opens above the picker ({entries:?}, picker {picker:?})");
            } else {
                assert!(top >= picker.bottom() - 0.5, "{case}: the list opens below the picker ({entries:?}, picker {picker:?})");
            }
            crate::support::key(&mut h, arrow, Modifiers::NONE);
            h.run_steps(1);
            let want = entries.iter().find(|e| e.0 == entered).expect("entry").1;
            let got = focused(&h);
            assert!(
                got.as_ref().is_some_and(|f| f.0 == entered && f.1.is_some_and(|r| same(r, want))),
                "{case}: the arrow moves the focus from the picker to the list's entry {entered}, got {got:?}"
            );
            crate::support::key(&mut h, arrow, Modifiers::NONE);
            h.run_steps(1);
            assert_eq!(focused(&h).map(|f| f.0).as_deref(), Some(walked), "{case}: the next arrow walks the list");
            crate::support::key(&mut h, Key::Enter, Modifiers::NONE);
            h.run_steps(2);
            assert_eq!(lowest_picker(&h).1, walked, "{case}: Enter picks the entry the arrows reached");
            assert!(h.state().dialog.is_some(), "{case}: picking an entry leaves the dialog open");
        }
    }
}
