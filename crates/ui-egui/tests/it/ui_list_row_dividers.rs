//! The rows of the panels that list things are kept apart by a line between one row and the next.

use effectcraft_engine::Session;
use effectcraft_engine::project::LayerId;
use effectcraft_ui_egui::EffectcraftApp;
use effectcraft_ui_egui::dock::PanelKind;
use egui::{Rect, pos2, vec2};
use egui_kittest::Harness;
use serde_json::json;

/// A comp with one solid layer, selected.
fn session() -> (Session, u64) {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Main", "width": 200, "height": 100, "frameRate": 30, "duration": 2})).unwrap();
    let layer = s.execute("layer.newSolid", json!({"width": 100, "height": 60, "color": [0, 0, 1]})).unwrap()["layer"].as_u64().unwrap();
    (s, layer)
}

fn harness(s: Session, panel: PanelKind, setup: impl FnOnce(&mut EffectcraftApp)) -> Harness<'static, EffectcraftApp> {
    let mut app = EffectcraftApp::new(s);
    setup(&mut app);
    // The Timeline's inline expression field has no accessible name, which these tests are not about.
    let mut h = Harness::builder()
        .with_accessibility_check(panel != PanelKind::Timeline)
        .with_size(vec2(1600.0, 900.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| app);
    h.run_steps(2);
    // Shown once the app is up: the first frames may bring another tab of its group forward.
    h.state_mut().show_panel(panel);
    h.run_steps(4);
    h
}

/// The rows whose automation id is `prefix`, the row's key, then `suffix`, top down. A dot in the
/// key marks a control inside a row, except for effects, whose ids have dots (their star ends in one).
fn rows(h: &Harness<'_, EffectcraftApp>, prefix: &str, suffix: &str) -> Vec<Rect> {
    let mut out: Vec<Rect> = h
        .state()
        .auto
        .query(prefix)
        .into_iter()
        .filter(|e| {
            e.id.strip_prefix(prefix)
                .and_then(|rest| rest.strip_suffix(suffix))
                .is_some_and(|key| if prefix == "effects.item." { !key.ends_with(".star") } else { !key.contains('.') })
        })
        .map(|e| Rect::from_min_size(pos2(e.rect[0], e.rect[1]), vec2(e.rect[2], e.rect[3])))
        .collect();
    out.sort_by(|a, b| a.center().y.total_cmp(&b.center().y));
    out
}

fn horizontal_lines(h: &Harness<'_, EffectcraftApp>) -> Vec<[egui::Pos2; 2]> {
    fn walk(s: &egui::Shape, out: &mut Vec<[egui::Pos2; 2]>) {
        match s {
            egui::Shape::LineSegment { points, stroke } if stroke.width > 0.0 && (points[0].y - points[1].y).abs() < 0.01 => out.push(*points),
            egui::Shape::Vec(v) => v.iter().for_each(|s| walk(s, out)),
            _ => {}
        }
    }
    let mut out = vec![];
    for c in &h.output().shapes {
        walk(&c.shape, &mut out);
    }
    out
}

/// A long horizontal line passes through column `x`, below the middle of `a` and above that of `b`.
fn divided_at(h: &Harness<'_, EffectcraftApp>, a: Rect, b: Rect, x: f32) -> bool {
    horizontal_lines(h).iter().any(|[p, q]| {
        let (left, right) = (p.x.min(q.x), p.x.max(q.x));
        p.y > a.center().y && p.y < b.center().y && left <= x && right >= x && right - left > 80.0
    })
}

#[track_caller]
fn first_two_are_divided(h: &Harness<'_, EffectcraftApp>, prefix: &str, suffix: &str) {
    let r = rows(h, prefix, suffix);
    assert!(r.len() >= 2, "two {prefix} rows, found {}", r.len());
    assert!(divided_at(h, r[0], r[1], r[0].center().x), "a line between the first two {prefix} rows");
}

#[test]
fn project_items_are_divided() {
    let (s, _) = session();
    let h = harness(s, PanelKind::Project, |_| {});
    first_two_are_divided(&h, "project.item.", "");
}

#[test]
fn history_states_are_divided() {
    let (s, _) = session();
    let h = harness(s, PanelKind::History, |_| {});
    first_two_are_divided(&h, "history.state.", "");
}

#[test]
fn effect_controls_rows_are_divided() {
    let (mut s, _) = session();
    s.execute("effect.apply", json!({"effect": "Gaussian Blur"})).unwrap();
    let h = harness(s, PanelKind::EffectControls, |_| {});
    first_two_are_divided(&h, "effectControls.row.", "");
}

#[test]
fn effect_controls_line_goes_under_a_property_and_its_open_slider() {
    let (mut s, layer) = session();
    s.execute("effect.apply", json!({"effect": "Gaussian Blur"})).unwrap();
    let effects = s.active_comp().unwrap().layer(LayerId(layer)).unwrap().props.group("effects").unwrap();
    let blurriness = effects.groups().next().unwrap().props().into_iter().find(|p| p.match_id == "blurriness").unwrap().uid;
    let h = harness(s, PanelKind::EffectControls, |app| {
        app.ui.fx_slider_open.insert(blurriness);
    });
    let r = rows(&h, "effectControls.row.", "");
    let row = h.state().auto.find(&format!("effectControls.row.{blurriness}")).expect("the Blurriness row").rect;
    let row = Rect::from_min_size(pos2(row[0], row[1]), vec2(row[2], row[3]));
    let next = *r.iter().find(|n| n.min.y > row.center().y).expect("a row after Blurriness");
    assert!(next.min.y > row.max.y + 4.0, "the slider is open below the row");
    // Near the left edge, where the slider itself does not reach.
    let x = row.min.x + 10.0;
    let lines: Vec<f32> = horizontal_lines(&h)
        .iter()
        .filter(|[p, q]| p.x.min(q.x) <= x && p.x.max(q.x) >= x)
        .map(|[p, _]| p.y)
        .filter(|y| *y > row.center().y && *y < next.center().y)
        .collect();
    assert!(!lines.is_empty(), "a line under the slider");
    assert!(lines.iter().all(|y| *y > row.max.y + 4.0), "no line between the property and its slider: {lines:?}");
}

#[test]
fn properties_transform_rows_are_divided() {
    let (s, _) = session();
    let h = harness(s, PanelKind::Properties, |_| {});
    first_two_are_divided(&h, "properties.prop.", ".stopwatch");
}

#[test]
fn effects_and_presets_folders_and_effects_are_divided() {
    let (s, _) = session();
    let h = harness(s, PanelKind::EffectsPresets, |app| {
        app.ui.effects_open.insert("3D Channel".into());
    });
    first_two_are_divided(&h, "effects.category.", "");
    first_two_are_divided(&h, "effects.item.", "");
}

#[test]
fn metadata_rows_are_divided() {
    let (mut s, _) = session();
    s.state.project_selection = vec![s.active_comp_id().unwrap()];
    let h = harness(s, PanelKind::Metadata, |_| {});
    let r = rows(&h, "metadata.item.", "");
    assert!(r.len() >= 2, "two metadata rows, found {}", r.len());
    assert!(divided_at(&h, r[0], r[1], r[0].min.x + 10.0), "a line between the first two metadata rows");
}

#[test]
fn render_queue_items_are_divided() {
    let (mut s, _) = session();
    s.execute("renderQueue.add", json!({})).unwrap();
    s.execute("renderQueue.add", json!({})).unwrap();
    let h = harness(s, PanelKind::RenderQueue, |_| {});
    first_two_are_divided(&h, "renderQueue.item.", ".row");
}

#[test]
fn opened_timeline_rows_are_divided_in_the_layer_outline() {
    let (mut s, layer) = session();
    let props = &s.active_comp().unwrap().layer(LayerId(layer)).unwrap().props;
    let transform = props.group("transform").unwrap().uid;
    let uid = |path: &str| props.prop(path).unwrap().uid;
    let (anchor, position, scale) = (uid("transform/anchor"), uid("transform/position"), uid("transform/scale"));
    s.execute("prop.setExpression", json!({"layer": layer, "prop": position, "expression": "value"})).unwrap();
    let h = harness(s, PanelKind::Timeline, |app| {
        app.ui.timeline.open_layers.insert(layer);
        app.ui.timeline.open_groups.insert(transform);
    });
    let rect = |auto: String| {
        let e = h.state().auto.find(&auto).unwrap_or_else(|| panic!("no {auto}"));
        Rect::from_min_size(pos2(e.rect[0], e.rect[1]), vec2(e.rect[2], e.rect[3]))
    };
    let group = rect(format!("timeline.group.{transform}.name"));
    let anchor = rect(format!("timeline.prop.{anchor}.row"));
    let position_row = rect(format!("timeline.prop.{position}.row"));
    let expression = rect(format!("timeline.prop.{position}.expression"));
    let scale = rect(format!("timeline.prop.{scale}.row"));
    // Near the rows' left edge: the time graph's own lines do not reach there.
    let x = anchor.min.x + 20.0;
    assert!(divided_at(&h, group, anchor, x), "a line under a group row");
    assert!(divided_at(&h, anchor, position_row, x), "a line under a property row");
    assert!(divided_at(&h, expression, scale, x), "a line under an expression row");
}
