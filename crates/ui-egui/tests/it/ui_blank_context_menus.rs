//! Right-click actions in the blank Project and Timeline areas, and on Timeline property and
//! shape path names.
use crate::gpu_test::RenderSerial;
use effectcraft_engine::Session;
use effectcraft_engine::project::ItemKind;
use effectcraft_ui_egui::{Dialog, EffectcraftApp, dock::PanelKind};
use egui::{Event, Modifiers, PointerButton, Pos2, Rect, pos2, vec2};
use egui_kittest::{Harness, kittest::Queryable as _};
use serde_json::json;

fn harness() -> Harness<'static, EffectcraftApp> {
    let mut session = Session::default();
    session.execute("comp.new", json!({"name":"Empty", "width":640,"height":360,"duration":4})).unwrap();
    let mut h = Harness::builder()
        .with_size(vec2(1600.0, 1000.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(session));
    // English whatever the system language: the menu items found below by label are translated.
    h.state_mut().session.prefs.general.language = "en".into();
    h.run_steps(3);
    h
}
fn rect(h: &Harness<'_, EffectcraftApp>, id: &str) -> Rect {
    let e = h.state().auto.find(id).unwrap_or_else(|| panic!("missing {id}"));
    Rect::from_min_size(pos2(e.rect[0], e.rect[1]), vec2(e.rect[2], e.rect[3]))
}
fn snapshot(h: &mut Harness<'_, EffectcraftApp>, name: &str) {
    if let Ok(dir) = std::env::var("BLANK_CONTEXT_MENU_SNAPSHOTS") {
        h.render_serialized().unwrap().save(format!("{dir}/{name}.png")).unwrap();
    }
}
fn right_click(h: &mut Harness<'_, EffectcraftApp>, p: Pos2) {
    for pressed in [true, false] {
        h.input_mut().events.push(Event::PointerMoved(p));
        h.input_mut().events.push(Event::PointerButton { pos: p, button: PointerButton::Secondary, pressed, modifiers: Modifiers::NONE });
        h.step();
    }
    h.run_steps(3);
}

#[test]
fn timeline_blank_outline_and_time_graph_offer_the_new_submenu() {
    for graph in [false, true] {
        let mut h = harness();
        let area = rect(&h, "timeline.layerMarquee");
        let p = if graph { pos2(area.max.x + 150.0, area.center().y) } else { area.center() };
        right_click(&mut h, p);
        h.get_by_label("New").click();
        h.run_steps(3);
        snapshot(&mut h, if graph { "timeline-graph" } else { "timeline-outline" });
        assert!(h.query_by_label("Null Object").is_some());
    }
}

/// The blank viewer can create a primitive and still offers composition commands.
#[test]
fn blank_viewer_menu_creates_a_3d_primitive() {
    use effectcraft_engine::project::{LayerSource, PrimitiveKind};

    let mut h = harness();
    let p = rect(&h, "viewer.comp").center();
    right_click(&mut h, p);
    assert!(h.query_by_label("Reveal Composition in Project").is_some());
    assert!(h.state().auto.find("viewer.context.preview").is_some());
    assert!(h.state().auto.find("viewer.context.layout").is_some());
    h.get_by_label("New").click();
    h.run_steps(3);
    h.get_by_label("3D Primitive").click();
    h.run_steps(3);
    h.get_by_label("Cube").click();
    h.run_steps(3);
    let comp = h.state().session.active_comp().unwrap();
    assert!(matches!(comp.layers[0].source, LayerSource::Primitive { kind: PrimitiveKind::Cube }));
}

/// Right-clicking the composition in the viewer offers Composition Settings…, which opens on the
/// comp the viewer shows.
#[test]
fn viewer_menu_opens_composition_settings() {
    let mut h = harness();
    let comp = h.state().session.active_comp_id().unwrap();
    let p = rect(&h, "viewer.comp").center();
    right_click(&mut h, p);
    h.get_by_label("Composition Settings…").click();
    h.run_steps(3);
    assert_eq!(h.state().dialog, Some(Dialog::CompSettings));
    assert_eq!(h.state().session.active_comp_id(), Some(comp));
}

#[test]
fn project_item_and_timeline_layer_keep_their_own_context_menus() {
    let mut h = harness();
    let comp = h.state().session.active_comp_id().unwrap();
    let p = rect(&h, &format!("project.item.{}.name", comp.0)).center();
    right_click(&mut h, p);
    assert!(h.query_by_label("Open Composition").is_some());
    assert!(h.query_by_label("New Folder").is_none());
    egui::Popup::close_all(&h.ctx);
    h.state_mut().session.execute("layer.newNull", json!({})).unwrap();
    h.run_steps(3);
    let id = h.state().session.active_comp().unwrap().layers[0].id;
    let r = rect(&h, &format!("timeline.layer.{}.row", id.0));
    right_click(&mut h, pos2(r.min.x + 210.0, r.center().y));
    assert!(h.query_by_label("Duplicate").is_some());
    assert!(h.query_by_label("Composition Settings…").is_none());
}

#[test]
fn timeline_property_names_have_the_property_menu() {
    let mut h = harness();
    let layer = h.state_mut().session.execute("layer.newSolid", json!({"name": "Plate", "color": "#406080"})).unwrap()["layer"].as_u64().unwrap();
    h.state_mut().session.execute("prop.set", json!({"layer": layer, "path": "transform/rotation", "value": 30})).unwrap();
    let props =
        |h: &Harness<'_, EffectcraftApp>| h.state().session.active_comp().unwrap().layer(effectcraft_engine::project::LayerId(layer)).unwrap().props.clone();
    let uid = |h: &Harness<'_, EffectcraftApp>, path: &str| props(h).prop(path).unwrap().uid;
    h.state_mut().ui.timeline.open_layers.insert(layer);
    let transform = props(&h).sub("transform").unwrap().uid;
    h.state_mut().ui.timeline.open_groups.insert(transform);
    h.run_steps(3);
    let menu = |h: &mut Harness<'_, EffectcraftApp>, uid: u64| {
        let p = rect(h, &format!("timeline.prop.{uid}.name")).center();
        right_click(h, p);
    };
    let choose = |h: &mut Harness<'_, EffectcraftApp>, uid: u64, entry: &str| {
        let p = rect(h, &format!("timeline.prop.{uid}.menu.{entry}")).center();
        for pressed in [true, false] {
            h.input_mut().events.push(Event::PointerMoved(p));
            h.input_mut().events.push(Event::PointerButton { pos: p, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE });
            h.step();
        }
        h.run_steps(3);
    };
    let rotation = uid(&h, "transform/rotation");
    menu(&mut h, rotation);
    assert!(h.query_by_label("Edit Value…").is_some());
    assert!(h.query_by_label("Separate Dimensions").is_none(), "only Position separates");
    egui::Popup::close_all(&h.ctx);
    let position = uid(&h, "transform/position");
    menu(&mut h, position);
    choose(&mut h, position, "separateDimensions");
    assert!(props(&h).prop("transform/positionX").is_some(), "separated");
    let x = uid(&h, "transform/positionX");
    menu(&mut h, x);
    choose(&mut h, x, "separateDimensions");
    assert!(props(&h).prop("transform/positionX").is_none(), "joined");
}

/// #3237: right-clicking a Rectangle Path row in the Timeline offers After Effects' Convert To
/// Bezier Path, which turns that path into an editable one; the shape group holding it offers the
/// same and converts the parametric paths inside it.
#[test]
fn timeline_parametric_shape_path_menu_converts_to_bezier() {
    use effectcraft_engine::project::{LayerId, PropGroup};
    let mut h = harness();
    let layer = h.state_mut().session.execute("layer.newShape", json!({"kind": "rect", "size": [120, 80]})).unwrap()["layer"].as_u64().unwrap();
    let contents =
        |h: &Harness<'_, EffectcraftApp>| h.state().session.active_comp().unwrap().layer(LayerId(layer)).unwrap().props.sub("contents").unwrap().clone();
    fn groups(g: &PropGroup, out: &mut Vec<(u64, String)>) {
        out.push((g.uid, g.match_id.clone()));
        for c in g.groups() {
            groups(c, out);
        }
    }
    let all = |h: &Harness<'_, EffectcraftApp>| {
        let mut out = Vec::new();
        groups(&contents(h), &mut out);
        out
    };
    let find = |h: &Harness<'_, EffectcraftApp>, ids: &[&str]| all(h).into_iter().find(|(_, m)| ids.contains(&m.as_str())).map(|(u, _)| u);
    let open = |h: &mut Harness<'_, EffectcraftApp>| {
        h.state_mut().ui.timeline.open_layers.insert(layer);
        for (uid, _) in all(&*h) {
            h.state_mut().ui.timeline.open_groups.insert(uid);
        }
        h.run_steps(3);
    };
    let choose = |h: &mut Harness<'_, EffectcraftApp>, row: u64| {
        let p = rect(h, &format!("timeline.group.{row}.name")).center();
        right_click(h, p);
        assert!(h.query_by_label("Convert To Bezier Path").is_some(), "the menu offers Convert To Bezier Path");
        let p = rect(h, &format!("timeline.group.{row}.menu.convertToBezier")).center();
        for pressed in [true, false] {
            h.input_mut().events.push(Event::PointerMoved(p));
            h.input_mut().events.push(Event::PointerButton { pos: p, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE });
            h.step();
        }
        h.run_steps(3);
    };
    let group = find(&h, &["group"]).expect("a shape group");
    let path = find(&h, &["rect"]).expect("a Rectangle Path");
    // The Rectangle Path's own row.
    open(&mut h);
    snapshot(&mut h, "shape-path-rows");
    choose(&mut h, path);
    assert!(find(&h, &["rect"]).is_none(), "the rectangle is converted");
    assert!(find(&h, &["path"]).is_some(), "it is a bezier path now");
    assert_eq!(h.state().session.history.undo.last().map(|u| u.0.as_str()), Some("Convert To Bezier Path"));
    // A bezier path has nothing to convert: its row has no such entry.
    let bezier = find(&h, &["path"]).unwrap();
    open(&mut h);
    let p = rect(&h, &format!("timeline.group.{bezier}.name")).center();
    right_click(&mut h, p);
    assert!(h.query_by_label("Convert To Bezier Path").is_none(), "a bezier path has no Convert To Bezier Path");
    egui::Popup::close_all(&h.ctx);
    // The shape group's row converts the rectangle inside it.
    h.state_mut().session.execute("edit.undo", json!({})).unwrap();
    assert_eq!(find(&h, &["rect"]), Some(path), "undo restores the rectangle");
    open(&mut h);
    choose(&mut h, group);
    assert!(find(&h, &["rect"]).is_none(), "the group's rectangle is converted");
    assert!(find(&h, &["path"]).is_some());
    // A keyframed rectangle would lose its animation: the group leaves it out (and so has nothing
    // to offer), while the path's own row still converts it, as After Effects does.
    h.state_mut().session.execute("edit.undo", json!({})).unwrap();
    let size = contents(&h).find_group(path).unwrap().get("size").unwrap().uid;
    h.state_mut().session.execute("prop.addKey", json!({"layer": layer, "path": format!("@{size}"), "time": 0.0, "value": [120, 80]})).unwrap();
    open(&mut h);
    let p = rect(&h, &format!("timeline.group.{group}.name")).center();
    right_click(&mut h, p);
    assert!(h.query_by_label("Convert To Bezier Path").is_none(), "nothing static to convert in the group");
    egui::Popup::close_all(&h.ctx);
    h.run_steps(3);
    choose(&mut h, path);
    assert!(find(&h, &["rect"]).is_none(), "the path's own row converts an animated rectangle");
}

/// The rows of a context menu touch: a gap between two entries highlighted neither and
/// swallowed a click there.
#[test]
fn context_menu_rows_leave_no_gap_between_them() {
    let mut h = harness();
    let p = rect(&h, "project.empty").center();
    right_click(&mut h, p);
    let rows = ["newComp", "newFolder", "import"].map(|key| rect(&h, &format!("project.context.{key}")));
    for pair in rows.windows(2) {
        assert!((pair[1].top() - pair[0].bottom()).abs() < 0.5, "gap between {:?} and {:?}", pair[0], pair[1]);
    }
    snapshot(&mut h, "project-rows");
}

#[test]
fn timeline_layer_context_menu_places_effects_between_blending_mode_and_arrange() {
    let mut h = harness();
    let layer = h.state_mut().session.execute("layer.newNull", json!({"name": "Null"})).unwrap()["layer"].as_u64().unwrap();
    h.run_steps(3);
    let r = rect(&h, &format!("timeline.layer.{layer}.row"));
    right_click(&mut h, pos2(r.min.x + 210.0, r.center().y));
    let blending = h.get_by_label("Blending Mode").rect();
    let effects = h.get_by_label("Effects").rect();
    let arrange = h.get_by_label("Arrange").rect();
    assert!(blending.bottom() <= effects.top() && effects.bottom() <= arrange.top(), "Effects between Blending Mode and Arrange");
}

/// #1611: the layer context menu has Layer Styles between Blending Mode and Effects.
#[test]
fn timeline_layer_context_menu_has_layer_styles_submenu() {
    let mut h = harness();
    let solid = h.state_mut().session.execute("layer.newSolid", json!({"name": "Solid", "color": "#406080"})).unwrap()["layer"].as_u64().unwrap();
    h.run_steps(3);
    let r = rect(&h, &format!("timeline.layer.{solid}.row"));
    right_click(&mut h, pos2(r.min.x + 210.0, r.center().y));
    let blending = h.get_by_label("Blending Mode").rect();
    let styles = h.get_by_label("Layer Styles").rect();
    let effects = h.get_by_label("Effects").rect();
    assert!(blending.bottom() <= styles.top() && styles.bottom() <= effects.top(), "Layer Styles between Blending Mode and Effects");
}

/// #1809: Reveal Layer Source in Project shows the source in a large project: it clears the
/// Project panel's search, opens the folders holding the item and selects it.
#[test]
fn timeline_layer_context_menu_reveals_the_source_in_project() {
    let mut h = harness();
    let layer = h.state_mut().session.execute("layer.newSolid", json!({"name": "Plate", "color": "#406080"})).unwrap()["layer"].as_u64().unwrap();
    let solid = h.state().session.project.items.values().find(|i| matches!(i.kind, ItemKind::Solid(_))).unwrap().id;
    let outer = h.state_mut().session.execute("project.newFolder", json!({"name": "Assets"})).unwrap()["item"].as_u64().unwrap();
    let inner = h.state_mut().session.execute("project.newFolder", json!({"name": "Plates"})).unwrap()["item"].as_u64().unwrap();
    h.state_mut().session.execute("project.move", json!({"items": [inner], "folder": outer})).unwrap();
    h.state_mut().session.execute("project.move", json!({"items": [solid.0], "folder": inner})).unwrap();
    h.state_mut().session.execute("project.select", json!({"items": []})).unwrap();
    h.state_mut().ui.project_open_folders.clear();
    h.state_mut().ui.project_search = "no such item".into();
    h.run_steps(3);
    assert!(h.state().auto.find(&format!("project.item.{}", solid.0)).is_none(), "the source starts hidden");
    let r = rect(&h, &format!("timeline.layer.{layer}.row"));
    right_click(&mut h, pos2(r.min.x + 210.0, r.center().y));
    h.get_by_label("Reveal Layer Source in Project").click();
    h.run_steps(3);
    assert_eq!(h.state().session.state.project_selection, vec![solid]);
    assert_eq!(h.state().ui.focused, PanelKind::Project);
    assert!(h.state().ui.project_search.is_empty(), "the search is cleared");
    assert!([outer, inner].iter().all(|folder| h.state().ui.project_open_folders.contains(folder)), "the folders holding the source open");
    assert!(h.state().auto.find(&format!("project.item.{}", solid.0)).is_some(), "the source row is visible");
    // In a mixed selection the command still appears when the right-clicked layer has no source,
    // because the menu acts on the solid layer too.
    let shape = h.state_mut().session.execute("layer.newShape", json!({"kind": "none"})).unwrap()["layer"].as_u64().unwrap();
    h.state_mut().session.execute("layer.select", json!({"layers": [shape, layer]})).unwrap();
    h.run_steps(3);
    let r = rect(&h, &format!("timeline.layer.{shape}.row"));
    right_click(&mut h, pos2(r.min.x + 210.0, r.center().y));
    h.get_by_label("Reveal Layer Source in Project").click();
    h.run_steps(3);
    assert_eq!(h.state().session.state.project_selection, vec![solid], "the solid's source, not the shape");
}

/// #976: a layer's context menu has After Effects' Markers ▸ Add Marker, which marks the layer that
/// was right-clicked (not the one selected before, and not the composition) at the current time.
#[test]
fn layer_context_menu_adds_a_layer_marker() {
    let mut h = harness();
    let solid = |h: &mut Harness<'_, EffectcraftApp>, name: &str| -> u64 {
        h.state_mut().session.execute("layer.newSolid", json!({"name": name, "color": "#406080"})).unwrap()["layer"].as_u64().unwrap()
    };
    let (below, top) = (solid(&mut h, "Below"), solid(&mut h, "Top"));
    h.state_mut().session.execute("layer.select", json!({"layers": [below]})).unwrap();
    h.state_mut().session.execute("time.set", json!({"time": 1.5})).unwrap();
    h.run_steps(3);
    let r = rect(&h, &format!("timeline.layer.{top}.row"));
    right_click(&mut h, pos2(r.min.x + 210.0, r.center().y));
    h.get_by_label("Markers").click();
    h.run_steps(3);
    snapshot(&mut h, "layer-markers");
    h.get_by_label("Add Marker").click();
    h.run_steps(3);
    let now = h.state().session.time().seconds();
    let comp = h.state().session.active_comp().unwrap();
    let markers = |id: u64| -> Vec<f64> { comp.layer(effectcraft_engine::project::LayerId(id)).unwrap().markers.iter().map(|m| m.time.seconds()).collect() };
    assert_eq!(markers(top), vec![now]);
    assert!((now - 1.5).abs() < 0.01, "at the current time: {now}");
    assert!(markers(below).is_empty(), "{:?}", markers(below));
    assert!(comp.markers.is_empty(), "no composition marker");
    assert_eq!(h.state().session.history.undo.last().map(|u| u.0.as_str()), Some("Add Marker"));
}

/// The background spans the layer rows. Only the winning hit target
/// should own New, and Escape must release it before the next click.
#[test]
fn timeline_layer_menu_is_exclusive_and_dismisses_before_the_next_click() {
    let mut h = harness();
    let layer = h.state_mut().session.execute("layer.newNull", json!({})).unwrap()["layer"].as_u64().unwrap();
    h.run_steps(3);
    let row = rect(&h, &format!("timeline.layer.{layer}.row"));
    right_click(&mut h, pos2(row.min.x + 210.0, row.center().y));
    assert!(h.state().auto.find("timeline.layerMenu.new").is_some());
    assert!(h.state().auto.find("timeline.context.outline.new").is_none());
    assert!(h.get_by_label("Markers").rect().is_positive());
    h.key_press(egui::Key::Escape);
    h.run_steps(3);
    assert!(h.query_by_label("Markers").is_none());
    assert!(h.state().auto.find("timeline.layerMenu.new").is_none());
    let empty = rect(&h, "timeline.empty").center();
    right_click(&mut h, empty);
    assert!(h.state().auto.find("timeline.context.graph.new").is_some());
    assert!(h.state().auto.find("timeline.layerMenu.new").is_none());
}

/// A Timeline cell menu (opened by a click on the Parent dropdown) is dismissed by Escape,
/// as the old popup was, and a second Escape does nothing.
#[test]
fn timeline_cell_menu_dismisses_on_escape() {
    let mut h = harness();
    let a = h.state_mut().session.execute("layer.newNull", json!({})).unwrap()["layer"].as_u64().unwrap();
    let _b = h.state_mut().session.execute("layer.newNull", json!({})).unwrap()["layer"].as_u64().unwrap();
    h.run_steps(3);
    let cell = rect(&h, &format!("timeline.layer.{a}.parent")).center();
    let closed = h.query_all_by_label_contains("Null").count();
    for pressed in [true, false] {
        h.input_mut().events.push(Event::PointerMoved(cell));
        h.input_mut().events.push(Event::PointerButton { pos: cell, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE });
        h.step();
    }
    h.run_steps(3);
    let open = h.query_all_by_label_contains("Null").count();
    assert!(open > closed, "the parent choices are listed");
    h.key_press(egui::Key::Escape);
    h.run_steps(3);
    assert_eq!(h.query_all_by_label_contains("Null").count(), closed, "Escape closed the cell menu");
}

#[test]
fn timeline_parent_choices_keep_the_full_hit_area_at_each_scale() {
    use effectcraft_engine::project::LayerId;

    let click = |h: &mut Harness<'_, EffectcraftApp>, pos: Pos2| {
        h.input_mut().events.push(Event::PointerMoved(pos));
        for pressed in [true, false] {
            h.input_mut().events.push(Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE });
            h.step();
        }
        h.run_steps(3);
    };
    for (width, scale) in [(1600.0, 100), (900.0, 100), (900.0, 130), (900.0, 80)] {
        let mut h = harness();
        h.state_mut().session.prefs.appearance.ui_scale = scale;
        h.run_steps(3);
        assert!((h.ctx.zoom_factor() - scale as f32 / 100.0).abs() < 0.01);
        h.set_size(vec2(width, 1000.0));
        let child = h.state_mut().session.execute("layer.newNull", json!({})).unwrap()["layer"].as_u64().unwrap();
        let parent = h.state_mut().session.execute("layer.newNull", json!({"name": "Null B"})).unwrap()["layer"].as_u64().unwrap();
        h.run_steps(3);
        // In a narrow workspace scroll the outline to its rightmost column first.
        h.state_mut().ui.timeline.outline_scroll = f32::MAX;
        h.run_steps(3);
        let cell = rect(&h, &format!("timeline.layer.{child}.parent")).center();
        click(&mut h, cell);
        snapshot(&mut h, &format!("parent-choices-{width}-{scale}"));
        let row = h.get_by_label("1. Null B").rect();
        assert!((row.width() - 160.0).abs() <= 0.5, "a short Parent list is 160 pt wide at {scale}%, got {row:?}");
        assert!(h.ctx.content_rect().contains_rect(row), "the whole choice stays visible at {width} pt, {scale}%");
        click(&mut h, row.right_center() - vec2(4.0, 0.0));
        let comp = h.state().session.active_comp().unwrap();
        assert_eq!(comp.layer(LayerId(child)).unwrap().parent, Some(LayerId(parent)), "the trailing part of the row selects the parent");
    }
}
