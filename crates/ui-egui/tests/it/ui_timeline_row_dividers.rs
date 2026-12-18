use effectcraft_engine::Session;
use effectcraft_engine::project::LayerId;
use effectcraft_ui_egui::EffectcraftApp;
use effectcraft_ui_egui::dock::PanelKind;
use egui::{Rect, pos2, vec2};
use egui_kittest::Harness;
use serde_json::json;

fn harness() -> (Harness<'static, EffectcraftApp>, u64, u64) {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Main", "width": 200, "height": 100, "frameRate": 30, "duration": 2})).unwrap();
    let layer = s.execute("layer.newSolid", json!({"width": 100, "height": 60, "color": [0, 0, 1]})).unwrap()["layer"].as_u64().unwrap();
    let props = &s.active_comp().unwrap().layer(LayerId(layer)).unwrap().props;
    let transform = props.group("transform").unwrap().uid;
    let position = props.prop("transform/position").unwrap().uid;
    let mut app = EffectcraftApp::new(s);
    app.show_panel(PanelKind::Timeline);
    app.ui.timeline.open_layers.insert(layer);
    app.ui.timeline.open_groups.insert(transform);
    let mut h = Harness::builder().with_size(vec2(1600.0, 900.0)).with_context_setup(effectcraft_ui_egui::framework::install_headless).build_eframe(|_| app);
    h.run_steps(4);
    (h, transform, position)
}

fn rect(h: &Harness<'_, EffectcraftApp>, auto: &str) -> Rect {
    let e = h.state().auto.find(auto).unwrap_or_else(|| panic!("no {auto}"));
    Rect::from_min_size(pos2(e.rect[0], e.rect[1]), vec2(e.rect[2], e.rect[3]))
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

fn divided_in_the_time_graph(h: &Harness<'_, EffectcraftApp>, row: Rect) -> bool {
    let outline = rect(h, "timeline.layerMarquee");
    horizontal_lines(h).iter().any(|[a, b]| (a.y - row.max.y).abs() <= 1.0 && a.x.max(b.x) > outline.max.x + 50.0)
}

#[test]
fn group_and_property_rows_are_divided_in_the_time_graph() {
    let (h, transform, position) = harness();
    let group_row = rect(&h, &format!("timeline.group.{transform}.name"));
    let prop_row = rect(&h, &format!("timeline.prop.{position}.row"));
    assert!(divided_in_the_time_graph(&h, prop_row), "a property row has a divider in the time graph");
    assert!(divided_in_the_time_graph(&h, group_row), "a group row has a divider in the time graph");
}
