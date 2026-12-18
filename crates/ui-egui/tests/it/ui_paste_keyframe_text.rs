//! Edit ▸ Paste with After Effects keyframe text on the system clipboard (#1908): in a fresh
//! session, with nothing copied in EffectCraft, the menu entry is enabled for the selected layer
//! and pastes the text's key. Without a layer to paste onto it stays disabled, and something
//! copied in EffectCraft is pasted instead of the text (egui_kittest, UI logic only).

use effectcraft_engine::Session;
use effectcraft_engine::time::Tick;
use effectcraft_ui_egui::EffectcraftApp;
use egui::{Event, PointerButton, Pos2, Rect, pos2, vec2};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use serde_json::json;

/// Keyframe text as After Effects writes it: Opacity 25 % at frame 12 of a 24 fps comp.
const KEYFRAME_TEXT: &str = "Adobe After Effects 9.0 Keyframe Data\n\n\tUnits Per Second\t24\n\tSource Width\t320\n\tSource Height\t180\n\
                             \tSource Pixel Aspect Ratio\t1\n\tComp Pixel Aspect Ratio\t1\n\nLayer\n\
                             Transform\tOpacity\n\tFrame\tpercent\t\n\t12\t25\t\n\nEnd of Keyframe Data\n";

/// A fresh session: a 24 fps comp with one solid, nothing copied, the system clipboard holding
/// keyframe text (read through the host's clipboard hook, as the macOS menu bar does).
fn harness() -> (Harness<'static, EffectcraftApp>, u64) {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Main", "width": 320, "height": 180, "frameRate": 24, "duration": 4})).unwrap();
    let layer = s.execute("layer.newSolid", json!({"name": "Solid", "color": "#406080"})).unwrap()["layer"].as_u64().unwrap();
    let mut app = EffectcraftApp::new(s);
    app.ui.start_screen = false;
    app.hooks.clipboard_text = Some(Box::new(|| Some(KEYFRAME_TEXT.into())));
    let mut h = Harness::builder().with_size(vec2(1400.0, 900.0)).with_context_setup(effectcraft_ui_egui::framework::install_headless).build_eframe(|_| app);
    h.run_steps(3);
    (h, layer)
}

fn select(h: &mut Harness<'_, EffectcraftApp>, layers: &[u64]) {
    h.state_mut().session.execute("layer.select", json!({ "layers": layers })).unwrap();
    h.run_steps(2);
}

fn rect(h: &Harness<'_, EffectcraftApp>, id: &str) -> Rect {
    let e = h.state().auto.find(id).unwrap_or_else(|| panic!("no {id}"));
    Rect::from_min_size(pos2(e.rect[0], e.rect[1]), vec2(e.rect[2], e.rect[3]))
}

fn click_at(h: &mut Harness<'_, EffectcraftApp>, p: Pos2) {
    h.input_mut().events.push(Event::PointerMoved(p));
    h.input_mut().events.push(Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: true, modifiers: Default::default() });
    h.step();
    h.input_mut().events.push(Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: false, modifiers: Default::default() });
    h.run_steps(2);
}

/// Whether the Edit menu lists Paste enabled (`ui.menu.list`, which the menu bars draw from).
fn paste_listed_enabled(h: &Harness<'_, EffectcraftApp>) -> bool {
    effectcraft_ui_egui::menus::menu_items(h.state()).into_iter().find(|e| e.id == "edit.paste").expect("Edit ▸ Paste is in the menu").enabled
}

/// Open the Edit menu and return the Paste row's place and whether it is drawn enabled.
fn open_paste_row(h: &mut Harness<'_, EffectcraftApp>) -> (Pos2, bool) {
    let edit = rect(h, "menu.Edit");
    click_at(h, edit.center());
    let row = h
        .query_all_by(|n| n.label().is_some_and(|l| l.split_whitespace().next() == Some("Paste") && !l.contains("Reversed") && !l.contains("Text")))
        .next()
        .expect("the Edit menu shows Paste");
    (row.rect().center(), !row.accesskit_node().is_disabled())
}

fn opacity_keys(h: &Harness<'_, EffectcraftApp>, layer: u64) -> Vec<(Tick, f64)> {
    let comp = h.state().session.active_comp().unwrap();
    let l = comp.layer(effectcraft_engine::project::LayerId(layer)).unwrap();
    l.props.prop("transform/opacity").unwrap().keys.iter().map(|k| (k.time, k.value.as_f64())).collect()
}

#[test]
fn edit_paste_takes_keyframe_text_in_a_fresh_session() {
    let (mut h, layer) = harness();
    select(&mut h, &[layer]);
    assert!(!h.state().session.is_enabled("edit.paste"), "nothing is copied in EffectCraft");
    assert!(paste_listed_enabled(&h), "Edit ▸ Paste is enabled for the keyframe text on the system clipboard");
    let (at, drawn_enabled) = open_paste_row(&mut h);
    assert!(drawn_enabled, "the menu bar draws Paste enabled");
    let undo = h.state().session.history.undo.len();
    click_at(&mut h, at);
    // Frame 12 at the text's 24 fps, on this 24 fps comp's frame grid.
    let frame = h.state().session.active_comp().unwrap().frame_rate.frame_duration();
    assert_eq!(opacity_keys(&h, layer), vec![(Tick(frame.0 * 12), 25.0)], "the text's Opacity key");
    assert_eq!(h.state().session.history.undo.len(), undo + 1, "one undo step");
}

/// With no layer selected there is nothing to paste the text onto: Paste stays disabled and the
/// project is left alone.
#[test]
fn edit_paste_without_a_layer_stays_disabled() {
    let (mut h, layer) = harness();
    select(&mut h, &[]);
    assert!(!paste_listed_enabled(&h));
    let (at, drawn_enabled) = open_paste_row(&mut h);
    assert!(!drawn_enabled, "the menu bar draws Paste disabled");
    let (revision, undo) = (h.state().session.revision, h.state().session.history.undo.len());
    click_at(&mut h, at);
    assert!(opacity_keys(&h, layer).is_empty());
    assert_eq!((h.state().session.revision, h.state().session.history.undo.len()), (revision, undo), "the project is untouched");
}

/// A layer copied in EffectCraft wins over the keyframe text: Paste pastes the layer.
#[test]
fn edit_paste_prefers_what_was_copied_in_effectcraft() {
    let (mut h, layer) = harness();
    select(&mut h, &[layer]);
    h.state_mut().session.execute("edit.copy", json!({})).unwrap();
    assert!(!h.state().session.state.clipboard.is_empty(), "the layer is copied");
    let before = h.state().session.active_comp().unwrap().layers.len();
    let (at, drawn_enabled) = open_paste_row(&mut h);
    assert!(drawn_enabled);
    click_at(&mut h, at);
    let comp = h.state().session.active_comp().unwrap();
    assert_eq!(comp.layers.len(), before + 1, "the copied layer is pasted");
    let ids: Vec<u64> = comp.layers.iter().map(|l| l.id.0).collect();
    for id in ids {
        assert!(opacity_keys(&h, id).is_empty(), "no key from the keyframe text");
    }
}

#[test]
fn edit_paste_reports_unmatched_keyframe_properties() {
    for partial in [false, true] {
        let (mut h, layer) = harness();
        select(&mut h, &[layer]);
        let text = if partial {
            KEYFRAME_TEXT.replace(
                "End of Keyframe Data",
                "Unknown\tThing\n\tFrame\tpercent\t\n\t12\t25\t\n\nEnd of Keyframe Data",
            )
        } else {
            KEYFRAME_TEXT.replace("Transform\tOpacity", "Unknown\tThing")
        };
        h.state_mut().hooks.clipboard_text = Some(Box::new(move || Some(text.clone())));

        let (at, drawn_enabled) = open_paste_row(&mut h);
        assert!(drawn_enabled);
        click_at(&mut h, at);

        assert_eq!(opacity_keys(&h, layer).len(), usize::from(partial), "valid keys still paste");
        assert!(h.state().ui.status.contains("Unknown Thing"), "{}", h.state().ui.status);
    }
}
