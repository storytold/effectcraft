//! Headless checks for the Composition viewer's interaction parity: bottom bar order, region of
//! interest drawing, rulers and guides, snapping, the shape Pen and motion-path key drags
//! (egui_kittest, UI logic only).

use crate::gpu_test::RenderSerial;
use effectcraft_engine::Session;
use effectcraft_engine::commands::shape_tool::PaintKind;
use effectcraft_engine::project::LayerId;
use effectcraft_ui_egui::EffectcraftApp;
use effectcraft_ui_egui::state::Tool;
use egui::{Event, Pos2, Rect, pos2, vec2};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use serde_json::json;

fn app() -> EffectcraftApp {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "View", "width": 640, "height": 360, "duration": 4})).unwrap();
    s.execute("layer.newSolid", json!({"name": "Plate", "color": "#406080", "width": 640, "height": 360})).unwrap();
    s.execute("layer.newSolid", json!({"name": "Box", "color": "#e04020", "width": 80, "height": 80})).unwrap();
    s.execute("edit.deselectAll", json!({})).unwrap();
    EffectcraftApp::new(s)
}

fn harness() -> Harness<'static, EffectcraftApp> {
    let mut h =
        Harness::builder().with_size(egui::vec2(1600.0, 1000.0)).with_context_setup(effectcraft_ui_egui::framework::install_headless).build_eframe(|_| app());
    h.run_steps(3);
    h
}

fn rect(h: &Harness<'_, EffectcraftApp>, id: &str) -> Rect {
    let e = h.state().auto.find(id).unwrap_or_else(|| panic!("no {id}"));
    Rect::from_min_size(pos2(e.rect[0], e.rect[1]), vec2(e.rect[2], e.rect[3]))
}

fn click(h: &mut Harness<'_, EffectcraftApp>, p: Pos2) {
    h.input_mut().events.push(Event::PointerMoved(p));
    h.step();
    h.input_mut().events.push(Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() });
    h.step();
    h.input_mut().events.push(Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed: false, modifiers: Default::default() });
    h.run_steps(2);
}

fn drag(h: &mut Harness<'_, EffectcraftApp>, from: Pos2, to: Pos2) {
    h.input_mut().events.push(Event::PointerMoved(from));
    h.input_mut().events.push(Event::PointerButton { pos: from, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() });
    h.step();
    for i in 1..=8 {
        h.input_mut().events.push(Event::PointerMoved(from + (to - from) * (i as f32 / 8.0)));
        h.step();
    }
    h.input_mut().events.push(Event::PointerButton { pos: to, button: egui::PointerButton::Primary, pressed: false, modifiers: Default::default() });
    h.run_steps(2);
}

/// #1218: frame stepping is optional, and consumes the whole wheel gesture including its
/// smoothed tail. Ctrl/Cmd+wheel still zooms.
#[test]
fn mouse_wheel_over_the_monitor_scrubs_frames() {
    let mut h = harness();
    h.state_mut().session.execute("prefs.set", json!({"key": "general.viewerWheelScrubbing", "value": true})).unwrap();
    let p = rect(&h, "viewer.area").center();
    h.input_mut().events.push(Event::PointerMoved(p));
    h.step();
    let t0 = h.state().session.time();
    let line = |dy: f32, modifiers: egui::Modifiers| Event::MouseWheel {
        unit: egui::MouseWheelUnit::Line,
        delta: vec2(0.0, dy),
        modifiers,
        phase: egui::TouchPhase::Move,
        source: egui::MouseWheelSource::Wheel,
    };
    let z0 = h.state().ui.viewer.zoom;
    h.input_mut().events.push(line(1.0, egui::Modifiers::NONE));
    h.step();
    let t1 = h.state().session.time();
    for _ in 0..20 {
        assert_eq!(h.state().ui.viewer.zoom, z0, "frame wheel must never zoom");
        h.step();
    }
    assert!(t1 > t0, "wheel up advanced the playhead ({t0:?} -> {t1:?})");
    h.input_mut().events.push(line(-2.0, egui::Modifiers::NONE));
    h.step();
    assert!(h.state().session.time() < t1, "two lines back moves before the single line forward");
    let z0 = h.state().ui.viewer.zoom;
    let t2 = h.state().session.time();
    let mods = egui::Modifiers { ctrl: true, command: true, ..Default::default() };
    h.input_mut().events.push(line(3.0, mods));
    h.step();
    assert_eq!(h.state().session.time(), t2, "Ctrl+wheel must not scrub");
    assert_ne!(h.state().ui.viewer.zoom, z0, "Ctrl+wheel still zooms");
}

#[test]
fn mouse_wheel_zooms_by_default_without_stepping_frames() {
    let mut h = harness();
    let p = rect(&h, "viewer.area").center();
    h.input_mut().events.push(Event::PointerMoved(p));
    h.step();
    let t0 = h.state().session.time();
    let z0 = h.state().ui.viewer.zoom;
    h.input_mut().events.push(Event::MouseWheel {
        unit: egui::MouseWheelUnit::Line,
        delta: vec2(0.0, 1.0),
        modifiers: egui::Modifiers::NONE,
        phase: egui::TouchPhase::Move,
        source: egui::MouseWheelSource::Wheel,
    });
    h.run_steps(20);
    assert_eq!(h.state().session.time(), t0);
    assert_ne!(h.state().ui.viewer.zoom, z0);
}

/// #4721: a row of open comps wider than the viewer scrolls instead of losing its end. The wheel
/// over the row moves it without zooming the view, the › arrow brings the last comp into reach so
/// it can be picked, and a clipped comp taking the keyboard focus is scrolled into view.
#[test]
fn an_overflowing_comp_row_scrolls_by_wheel_arrow_and_focus_without_zooming() {
    use effectcraft_engine::project::ItemId;
    let mut s = Session::default();
    let comps: Vec<(u64, String)> = (1..=16)
        .map(|i| {
            let name = format!("Lower Third Variant {i:02}");
            let id = s.execute("comp.new", json!({"name": name, "width": 320, "height": 180, "duration": 4})).unwrap()["comp"].as_u64().unwrap();
            (id, name)
        })
        .collect();
    s.state.open_comps = comps.iter().map(|(c, _)| ItemId(*c)).collect();
    s.state.active_comp = Some(ItemId(comps[0].0));
    let mut h = Harness::builder()
        .with_size(vec2(1600.0, 1000.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(s));
    h.run_steps(3);
    // A comp button's rect is the part of it inside the row: empty (no width) while clipped.
    let chip = |h: &Harness<'_, EffectcraftApp>, i: usize| rect(h, &format!("viewer.nav.{}", comps[i].0));
    let (first, last) = (0, comps.len() - 1);
    let (back, fwd) = (rect(&h, "viewer.nav.back"), rect(&h, "viewer.nav.forward"));
    assert!(chip(&h, last).width() <= 0.0, "the row overflows: the last comp starts clipped");
    // The wheel over the row moves it and leaves the view's zoom alone.
    let z0 = h.state().ui.viewer.zoom;
    let before = chip(&h, first);
    h.input_mut().events.push(Event::PointerMoved(before.center()));
    h.step();
    h.input_mut().events.push(Event::MouseWheel {
        unit: egui::MouseWheelUnit::Line,
        delta: vec2(0.0, -3.0),
        modifiers: egui::Modifiers::NONE,
        phase: egui::TouchPhase::Move,
        source: egui::MouseWheelSource::Wheel,
    });
    h.run_steps(20);
    assert_eq!(h.state().ui.viewer.zoom, z0, "the wheel over the comp row must not zoom the view");
    assert!(chip(&h, first).max.x < before.max.x, "the wheel moved the row");
    // The › arrow scrolls until the row's end; the last comp is then in view and can be picked.
    // The automation registry answers with the frame before the last one, and a click's scroll is
    // drawn one frame after its release, so every click gets two more frames before the row is
    // read again. A clipped comp ends at the arrow's edge; at the row's end the arrow is disabled
    // and a further click changes nothing.
    for _ in 0..comps.len() * 2 {
        let r = chip(&h, last);
        if r.width() > 0.0 && r.max.x < fwd.min.x - 0.5 {
            break;
        }
        click(&mut h, fwd.center());
        h.run_steps(2);
    }
    let end = chip(&h, last);
    assert!(end.width() > 0.0 && end.max.x <= fwd.min.x + 0.5, "the last comp {end:?} is in view before the arrow {fwd:?}");
    click(&mut h, end.center());
    assert_eq!(h.state().session.state.active_comp, Some(ItemId(comps[last].0)));
    // Keyboard focus on a clipped comp scrolls it into view.
    assert!(chip(&h, first).width() <= 0.0, "at the row's end the first comp is clipped");
    h.query_all_by_role_and_label(egui::accesskit::Role::Button, &comps[first].1)
        .find(|n| {
            // An overlap test: a clipped button reports a flipped rect, so its min and max are not reliable.
            let r = n.rect();
            r.max.x >= back.min.x - 0.5 && r.min.x <= fwd.max.x + 0.5 && fwd.y_range().contains(r.center().y)
        })
        .expect("the first comp's button in the viewer's row")
        .focus();
    h.run_steps(3);
    assert!(chip(&h, first).width() > 0.0, "the focused comp was scrolled into view");
}

/// Comp pixel → screen point.
fn screen(h: &Harness<'_, EffectcraftApp>, p: [f32; 2]) -> Pos2 {
    let c = rect(h, "viewer.comp");
    let z = c.width() / 640.0;
    c.min + vec2(p[0] * z, p[1] * z)
}

fn selection_harness() -> Harness<'static, EffectcraftApp> {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Selection", "width": 640, "height": 360, "duration": 4})).unwrap();
    for name in ["Back", "Front"] {
        s.execute("layer.newSolid", json!({"name": name, "color": "#406080", "width": 80, "height": 80})).unwrap();
    }
    s.execute("edit.deselectAll", json!({})).unwrap();
    let mut h = Harness::builder()
        .with_size(egui::vec2(1600.0, 1000.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(move |_| EffectcraftApp::new(s));
    h.run_steps(3);
    h
}

#[test]
fn viewer_click_selects_the_painted_group_inside_a_shape_layer() {
    let mut h = harness();
    let (layer, left, right) = {
        let s = &mut h.state_mut().session;
        let left = s.execute("shape.newShape", json!({"kind": "rect", "position": [200, 150], "size": [100, 100], "fill": "#ff8800"})).unwrap();
        let layer = left["layer"].as_u64().unwrap();
        let right = s
            .execute(
                "shape.newShape",
                json!({
                    "layer": layer,
                    "kind": "ellipse",
                    "position": [260, 150],
                    "size": [100, 100],
                    "fill": "#0088ff"
                }),
            )
            .unwrap();
        s.execute("edit.deselectAll", json!({})).unwrap();
        (LayerId(layer), left["group"].as_u64().unwrap(), right["group"].as_u64().unwrap())
    };
    h.run_steps(3);

    for (point, group) in [([200.0, 150.0], left), ([260.0, 150.0], right), ([230.0, 150.0], right)] {
        let target = screen(&h, point);
        click(&mut h, target);
        assert_eq!(h.state().session.state.selected_layers, [layer]);
        assert_eq!(h.state().session.state.selected_props, [(layer, group)]);
        assert!(h.state().auto.find(&format!("timeline.group.{group}.name")).is_some());
    }

    let s = &mut h.state_mut().session;
    let group = s.active_comp().unwrap().layer(layer).unwrap().props.find_group(right).unwrap();
    let opacity = group.sub("transform").unwrap().get("opacity").unwrap().uid;
    s.execute("prop.set", json!({"layer": layer.0, "prop": opacity, "value": 0.0})).unwrap();
    h.run_steps(40);
    let overlap = screen(&h, [230.0, 150.0]);
    click(&mut h, overlap);
    assert_eq!(h.state().session.state.selected_props, [(layer, left)], "transparent front paint does not intercept the pick");
}

#[test]
fn viewer_click_selects_a_group_on_its_projecting_stroke_cap() {
    let mut h = harness();
    let (layer, group) = {
        let s = &mut h.state_mut().session;
        let path = s.execute("shape.newPath", json!({"vertices": [[200, 120], [300, 220]], "fill": false, "stroke": "#0088ff", "strokeWidth": 40})).unwrap();
        let layer = LayerId(path["layer"].as_u64().unwrap());
        let group = path["group"].as_u64().unwrap();
        let shape_layer = s.active_comp().unwrap().layer(layer).unwrap();
        let cap = shape_layer.props.find_group(group).unwrap().prop("contents/stroke/cap").unwrap().uid;
        s.execute("prop.set", json!({"layer": layer.0, "prop": cap, "value": 2})).unwrap();
        s.execute("shape.newShape", json!({"layer": layer.0, "kind": "rect", "position": [230, 155], "size": [10, 10], "fill": "#ff8800"})).unwrap();
        s.execute("edit.deselectAll", json!({})).unwrap();
        (layer, group)
    };
    h.run_steps(3);

    // The usual layer bounds reach x=320, but the diagonal projecting cap reaches beyond them.
    let cap = screen(&h, [324.0, 220.0]);
    click(&mut h, cap);
    assert_eq!(h.state().session.state.selected_props, [(layer, group)]);
}

#[test]
fn viewer_click_skips_hidden_and_unsoloed_layers() {
    for switch in ["video", "solo"] {
        let mut h = selection_harness();
        let comp = h.state().session.active_comp().unwrap();
        let (front, back) = (comp.layers[0].id, comp.layers[1].id);
        let at = screen(&h, [320.0, 180.0]);
        click(&mut h, at);
        assert_eq!(h.state().session.state.selected_layers, vec![front]);
        let s = &mut h.state_mut().session;
        let (target, value) = if switch == "video" { (front, false) } else { (back, true) };
        s.execute("layer.setSwitch", json!({"layers": [target.0], "switch": switch, "value": value})).unwrap();
        s.execute("edit.deselectAll", json!({})).unwrap();
        h.run_steps(40); // Start a new click rather than a double-click.
        click(&mut h, at);
        assert_eq!(h.state().session.state.selected_layers, vec![back], "{switch}");
    }
}

#[test]
fn viewer_marquee_skips_hidden_and_unsoloed_layers() {
    for switch in ["video", "solo"] {
        let mut h = selection_harness();
        let comp = h.state().session.active_comp().unwrap();
        let (front, back) = (comp.layers[0].id, comp.layers[1].id);
        let (target, value) = if switch == "video" { (front, false) } else { (back, true) };
        h.state_mut().session.execute("layer.setSwitch", json!({"layers": [target.0], "switch": switch, "value": value})).unwrap();
        h.run_steps(3);
        let (from, to) = (screen(&h, [250.0, 110.0]), screen(&h, [390.0, 250.0]));
        drag(&mut h, from, to);
        assert_eq!(h.state().session.state.selected_layers, vec![back], "{switch}");
    }
}

#[test]
fn viewer_click_does_not_pick_through_hidden_or_locked_solo_layers() {
    for switch in ["video", "lock"] {
        let mut h = selection_harness();
        let front = h.state().session.active_comp().unwrap().layers[0].id;
        let s = &mut h.state_mut().session;
        s.execute("layer.setSwitch", json!({"layers": [front.0], "switch": "solo", "value": true})).unwrap();
        s.execute("layer.setSwitch", json!({"layers": [front.0], "switch": switch, "value": switch == "lock"})).unwrap();
        h.run_steps(3);
        let at = screen(&h, [320.0, 180.0]);
        click(&mut h, at);
        assert!(h.state().session.state.selected_layers.is_empty(), "{switch}");
    }
}

/// Solo is not time-dependent (as in After Effects): outside the soloed layer's in-out range the
/// viewer shows nothing, so neither the soloed layer nor the others can be picked.
#[test]
fn viewer_click_picks_nothing_while_the_solo_layer_is_inactive() {
    let mut h = selection_harness();
    let comp = h.state().session.active_comp().unwrap();
    let (front, back) = (comp.layers[0].id, comp.layers[1].id);
    let s = &mut h.state_mut().session;
    s.execute("layer.setSwitch", json!({"layers": [front.0], "switch": "solo", "value": true})).unwrap();
    let cid = s.active_comp_id().unwrap();
    std::sync::Arc::make_mut(&mut s.project).comp_mut(cid).unwrap().layer_mut(front).unwrap().in_point = effectcraft_engine::time::Tick::from_seconds_f64(1.0);
    h.run_steps(3);
    let at = screen(&h, [320.0, 180.0]);
    click(&mut h, at);
    assert!(h.state().session.state.selected_layers.is_empty(), "{back:?} stays excluded by solo");
}

#[test]
fn viewer_click_selects_the_topmost_layer_and_a_drag_moves_the_selected_one() {
    let mut h = selection_harness();
    let comp = h.state().session.active_comp().unwrap();
    let (front, back) = (comp.layers[0].id, comp.layers[1].id);
    h.state_mut().session.execute("layer.select", json!({"layers": [back.0]})).unwrap();
    h.run_steps(3);
    let at = screen(&h, [320.0, 180.0]);
    click(&mut h, at);
    assert_eq!(h.state().session.state.selected_layers, vec![front], "a click selects the layer in front of the selected one (#1535)");
    h.state_mut().session.execute("layer.select", json!({"layers": [back.0]})).unwrap();
    h.run_steps(40);
    let (front0, back0) = (position_and_anchor(&h, front).0, position_and_anchor(&h, back).0);
    drag(&mut h, at, at + vec2(60.0, 0.0));
    assert_eq!(h.state().session.state.selected_layers, vec![back]);
    assert_eq!(position_and_anchor(&h, front).0, front0, "the layer in front stays");
    assert!(position_and_anchor(&h, back).0[0] > back0[0] + 10.0, "the selected layer behind moves");
    h.state_mut().session.execute("edit.deselectAll", json!({})).unwrap();
    h.run_steps(40);
    let at = screen(&h, [300.0, 180.0]);
    click(&mut h, at);
    assert_eq!(h.state().session.state.selected_layers, vec![front], "nothing selected: the topmost layer");
}

/// A click, left or right, on a path of the selected layer, where a layer in front covers it, stays
/// on that path's layer rather than selecting the layer in front, so a double-click there
/// free-transforms the path (#1535 keeps this from `pick`).
#[test]
fn viewer_double_click_on_a_covered_path_of_the_selected_layer_free_transforms_it() {
    let mut h = selection_harness();
    let comp = h.state().session.active_comp().unwrap();
    let back = comp.layers[1].id;
    let s = &mut h.state_mut().session;
    s.execute("layer.select", json!({"layers": [back.0]})).unwrap();
    // In Back's own space (80×80): its top edge runs through comp (320, 150), under Front.
    s.execute("mask.new", json!({"layer": back.0, "vertices": [[10, 10], [70, 10], [70, 70], [10, 70]], "closed": true})).unwrap();
    h.run_steps(40);
    let at = screen(&h, [320.0, 150.0]);
    h.input_mut().events.push(Event::PointerMoved(at));
    h.step();
    // A right-click there acts on the path's layer too, as a left click does.
    for pressed in [true, false] {
        h.input_mut().events.push(Event::PointerButton { pos: at, button: egui::PointerButton::Secondary, pressed, modifiers: Default::default() });
        h.step();
    }
    h.run_steps(2);
    assert_eq!(h.state().session.state.selected_layers, vec![back], "a right-click on the path keeps its layer");
    h.key_press(egui::Key::Escape);
    h.run_steps(40);
    // Two clicks a frame apart: the first selects as a click does, the second double-clicks.
    for _ in 0..2 {
        for pressed in [true, false] {
            h.input_mut().events.push(Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() });
        }
        h.step();
    }
    h.run_steps(3);
    assert_eq!(h.state().session.state.selected_layers, vec![back], "the path's layer stays selected");
    assert_eq!(h.state().session.state.selected_vertices.len(), 4, "all the path's points are selected");
    assert!(h.state().auto.find("viewer.freeTransform.handle.0").is_some(), "the free-transform box is up");
}

/// The Composition viewer as the focused Tab stop leaves the keys to the app, and keeps its focus.
#[test]
fn the_focused_viewer_leaves_the_keys_to_the_app() {
    use craft_ui::runtime::focus::{FocusTarget, request};
    let viewer = egui::Id::unique("viewer-interact");
    let mut h = selection_harness();
    let layer = h.state().session.active_comp().unwrap().layers[0].id;
    let s = &mut h.state_mut().session;
    s.execute("layer.select", json!({"layers": [layer.0]})).unwrap();
    s.execute("mask.new", json!({"layer": layer.0, "vertices": [[10, 10], [70, 10], [70, 70], [10, 70]], "closed": true})).unwrap();
    h.run_steps(40);
    let at = screen(&h, [320.0, 150.0]);
    h.input_mut().events.push(Event::PointerMoved(at));
    h.step();
    for _ in 0..2 {
        for pressed in [true, false] {
            h.input_mut().events.push(Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() });
        }
        h.step();
    }
    h.run_steps(3);
    assert!(h.state().auto.find("viewer.freeTransform.handle.0").is_some(), "the free-transform box is up");
    request(&h.ctx, FocusTarget::Id(viewer));
    h.run_steps(2);
    assert_eq!(h.ctx.memory(|m| m.focused()), Some(viewer));
    assert_eq!(effectcraft_ui_egui::native_menu::text_field_window(&h.ctx), None, "the Edit menu's commands are the app's");
    key(&mut h, egui::Key::Escape, egui::Modifiers::NONE);
    assert!(h.state().auto.find("viewer.freeTransform.handle.0").is_none(), "Escape ends the free transform");
    assert_eq!(h.ctx.memory(|m| m.focused()), Some(viewer), "and the viewer keeps its focus");
    key(&mut h, egui::Key::H, egui::Modifiers::NONE);
    assert_eq!(h.state().ui.tool, Tool::Hand, "a tool shortcut runs");
    assert_eq!(h.ctx.memory(|m| m.focused()), Some(viewer));
}

/// A double-click where a precomp layer covers the selected layer opens the precomp: like a single
/// click, it acts on the topmost layer, which its first click selects (#1535).
#[test]
fn viewer_double_click_opens_the_topmost_layer_over_a_selected_one() {
    let mut s = Session::default();
    let inner = s.execute("comp.new", json!({"name": "Inner", "width": 80, "height": 80, "duration": 4})).unwrap()["comp"].as_u64().unwrap();
    s.execute("comp.new", json!({"name": "Main", "width": 640, "height": 360, "duration": 4})).unwrap();
    s.execute("layer.newSolid", json!({"name": "Back", "color": "#406080", "width": 200, "height": 200})).unwrap();
    s.execute("layer.addItem", json!({"item": "Inner"})).unwrap();
    let back = s.active_comp().unwrap().layers[1].id;
    s.execute("layer.select", json!({"layers": [back.0]})).unwrap();
    let mut h = Harness::builder()
        .with_size(egui::vec2(1600.0, 1000.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(move |_| EffectcraftApp::new(s));
    h.run_steps(40);
    let at = screen(&h, [320.0, 180.0]);
    h.input_mut().events.push(Event::PointerMoved(at));
    h.step();
    // Two clicks a frame apart: the first selects as a click does, the second double-clicks.
    for _ in 0..2 {
        for pressed in [true, false] {
            h.input_mut().events.push(Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() });
        }
        h.step();
    }
    h.run_steps(3);
    assert_eq!(h.state().session.active_comp_id().map(|c| c.0), Some(inner), "the precomp in front opens");
}

/// Each composition keeps its Resolution, saved with the project as in After Effects: chosen for
/// comp A in the viewer's popup, it is still A's after showing comp B, costs no undo step, keeps
/// A's cached frames and is read back from the saved file (#417).
#[test]
fn each_comp_keeps_its_viewer_resolution() {
    use effectcraft_ui_egui::state::Resolution;
    let mut h = harness();
    let a = h.state().session.active_comp_id().unwrap();
    let content = |h: &Harness<'_, EffectcraftApp>, c| {
        let s = h.state();
        s.frames.content_of(&s.session.project, s.session.revision, c)
    };
    let (before, steps) = (content(&h, a), h.state().session.history.undo.len());
    for id in ["viewer.resolution", "viewer.resolutionItem.1"] {
        let at = rect(&h, id).center();
        click(&mut h, at);
    }
    assert_eq!(h.state().viewer_res(), Resolution::Half);
    assert_eq!(h.state().session.project.comp(a).unwrap().resolution, Resolution::Half);
    assert_eq!(h.state().session.history.undo.len(), steps, "no undo step");
    assert_eq!(content(&h, a), before, "the comp's cached frames stay valid");
    // Comp B starts at Auto and gets its own (here through the control channel's `ui.set`).
    h.state_mut().session.execute("comp.new", json!({"name": "Other", "width": 320, "height": 180, "duration": 2})).unwrap();
    h.run_steps(3);
    let b = h.state().session.active_comp_id().unwrap();
    assert_ne!(a, b);
    assert_eq!(h.state().viewer_res(), Resolution::Auto);
    let (req, _reply) = effectcraft_ui_egui::control::ControlRequest::new("ui.set", json!({"viewer": {"res": "quarter"}}));
    let ctx = h.ctx.clone();
    let now = h.state().now();
    let _ = effectcraft_ui_egui::control::handle(h.state_mut(), &ctx, &req, now);
    assert_eq!(h.state().viewer_res(), Resolution::Quarter);
    let ctx = h.ctx.clone();
    assert_eq!(effectcraft_ui_egui::control::inspect(h.state(), &ctx)["ui"]["viewer"]["res"], json!("Quarter"));
    // Back to comp A: its resolution again.
    h.state_mut().session.open_comp(a);
    h.run_steps(3);
    assert_eq!(h.state().viewer_res(), Resolution::Half);
    assert!(h.state().viewer_scale(1.0, 1.0) == 0.5);
    // Saved and opened again.
    let path = std::env::temp_dir().join(format!("ec-viewer-res-{}.ecproj", std::process::id()));
    h.state_mut().session.execute("file.saveAs", json!({"path": path.to_string_lossy()})).unwrap();
    let mut s = Session::default();
    s.execute("file.open", json!({"path": path.to_string_lossy()})).unwrap();
    let _ = std::fs::remove_file(&path);
    s.open_comp(b);
    let app = EffectcraftApp::new(s);
    assert_eq!(app.viewer_res(), Resolution::Quarter);
    assert_eq!(app.session.project.comp(a).unwrap().resolution, Resolution::Half);
}

#[test]
fn bottom_bar_in_after_effects_order() {
    let h = harness();
    let order = [
        "viewer.magnification",
        "viewer.resolution",
        "viewer.fastPreviews",
        "viewer.transparency",
        "viewer.masks",
        "viewer.roi",
        "viewer.grid",
        "viewer.channel",
        "viewer.resetExposure",
        "viewer.exposure",
        "viewer.snapshot",
        "viewer.showSnapshot",
        "viewer.timecode",
    ];
    let xs: Vec<f32> = order.iter().map(|id| rect(&h, id).min.x).collect();
    assert!(xs.windows(2).all(|w| w[0] < w[1]), "{xs:?}");
}

#[test]
fn bottom_bar_popups_open_above_their_buttons() {
    for (button_id, item_prefix) in [("viewer.channel", "viewer.channelItem."), ("viewer.grid", "viewer.gridItem.")] {
        let mut h = harness();
        let button = rect(&h, button_id);
        click(&mut h, button.center());
        h.run_steps(3);
        let items: Vec<_> = h.state().auto.elements.iter().filter(|e| e.id.starts_with(item_prefix)).map(|e| (e.id.clone(), e.rect)).collect();
        assert!(!items.is_empty(), "{button_id} popup should be open");
        let lowest = items.iter().map(|(_, r)| r[1] + r[3]).fold(f32::NEG_INFINITY, f32::max);
        assert!(lowest <= button.min.y, "{button_id} popup bottom ({lowest}) overlaps its button top ({})", button.min.y);
    }
}

/// A window so short that less room is left above the bottom bar than the old 120-point minimum
/// list height: the Channel, Grid and 3D View popups (the last with a long list of cameras) stay
/// inside the window and off their buttons, scrolling instead of growing.
#[test]
fn bottom_bar_popups_stay_on_screen_and_off_their_buttons_in_a_short_window() {
    fn short_harness() -> Harness<'static, EffectcraftApp> {
        let mut s = Session::default();
        s.execute("comp.new", json!({"name": "View", "width": 640, "height": 360, "duration": 4})).unwrap();
        let solid = s.execute("layer.newSolid", json!({"color": "#406080", "width": 200, "height": 200})).unwrap()["layer"].as_u64().unwrap();
        s.execute("layer.setSwitch", json!({"layer": solid, "switch": "threeD", "value": true})).unwrap();
        for i in 0..24 {
            s.execute("layer.newCamera", json!({"name": format!("Camera {i}"), "position": [320, 180, -800], "poi": [320, 180, 0]})).unwrap();
        }
        let mut h = Harness::builder()
            .with_size(vec2(1600.0, SHORT_HEIGHT))
            .with_context_setup(effectcraft_ui_egui::framework::install_headless)
            .build_eframe(|_| EffectcraftApp::new(s));
        h.run_steps(3);
        h
    }
    const SHORT_HEIGHT: f32 = 200.0;
    for (button_id, popup_id, item_prefix) in [
        ("viewer.channel", "vw-channel-pop", "viewer.channelItem."),
        ("viewer.grid", "vw-grid-pop", "viewer.gridItem."),
        ("viewer.view3d", "vw-cam-pop", "viewer.view3dItem."),
    ] {
        let mut h = short_harness();
        let button = rect(&h, button_id);
        assert!(button.min.y < 128.0, "{button_id}: the window must leave under 128 points above the bar ({})", button.min.y);
        click(&mut h, button.center());
        h.run_steps(3);
        assert!(h.state().auto.elements.iter().any(|e| e.id.starts_with(item_prefix)), "{button_id} popup should be open");
        let area = h.ctx.memory(|m| m.area_rect(egui::Id::unique(popup_id).with("area"))).unwrap_or_else(|| panic!("{button_id} popup area"));
        let screen = h.ctx.content_rect();
        assert!(area.top() >= screen.top(), "{button_id} popup top ({}) is above the window", area.top());
        assert!(area.bottom() <= button.min.y, "{button_id} popup bottom ({}) covers its button (top {})", area.bottom(), button.min.y);
    }
}

#[test]
fn region_of_interest_is_drawn_in_the_viewer() {
    let mut h = harness();
    let at = rect(&h, "viewer.roi").center();
    click(&mut h, at);
    assert!(h.state().ui.viewer.roi_draw);
    let (a, b) = (screen(&h, [100.0, 50.0]), screen(&h, [300.0, 250.0]));
    drag(&mut h, a, b);
    let r = h.state().session.state.region_of_interest.expect("roi");
    assert!((r[0] - 100.0).abs() <= 2.0 && (r[1] - 50.0).abs() <= 2.0 && (r[2] - 200.0).abs() <= 3.0 && (r[3] - 200.0).abs() <= 3.0, "{r:?}");
    assert!(!h.state().ui.viewer.roi_draw);
    h.run_steps(3);
    assert!(h.state().auto.find("viewer.regionOfInterest").is_some());
    // The button clears it again.
    let at = rect(&h, "viewer.roi").center();
    click(&mut h, at);
    assert!(h.state().session.state.region_of_interest.is_none());
}

#[test]
fn rulers_make_guides_and_guides_move() {
    let mut h = harness();
    h.state_mut().ui.viewer.rulers = true;
    h.run_steps(3);
    let top = rect(&h, "viewer.ruler.top");
    let to = screen(&h, [0.0, 120.0]);
    drag(&mut h, pos2(to.x + 200.0, top.center().y), pos2(to.x + 200.0, to.y));
    let g = h.state().session.active_comp().unwrap().guides.clone();
    assert_eq!(g.len(), 1);
    assert!(!g[0].vertical && (g[0].position - 120.0).abs() <= 2.0, "{g:?}");
    // Drag the guide down with the Selection tool.
    let from = pos2(screen(&h, [500.0, 0.0]).x, screen(&h, [0.0, g[0].position as f32]).y);
    let to2 = pos2(from.x, screen(&h, [0.0, 200.0]).y);
    drag(&mut h, from, to2);
    let g = h.state().session.active_comp().unwrap().guides.clone();
    assert!((g[0].position - 200.0).abs() <= 2.0, "{g:?}");
}

#[test]
fn dragging_light_handles_moves_the_source_and_target_independently() {
    let mut h = harness();
    let s = &mut h.state_mut().session;
    let light = s.execute("layer.newLight", json!({"kind": "Spot", "position": [220, 130, -120], "poi": [410, 210, 0]})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.select", json!({"layers": [light]})).unwrap();
    h.run_steps(3);
    let values = |h: &Harness<'_, EffectcraftApp>| {
        let layer = h.state().session.active_comp().unwrap().layer(LayerId(light)).unwrap();
        ["transform/position", "transform/poi"].map(|p| layer.props.prop(p).unwrap().value.as_vec3())
    };
    let [position0, target0] = values(&h);
    let source = rect(&h, &format!("viewer.light.{light}.position")).center();
    drag(&mut h, source, source + vec2(50.0, 15.0));
    let [position1, target1] = values(&h);
    assert!(position1[0] > position0[0] && position1[1] > position0[1]);
    assert_eq!(target1, target0);

    let target = rect(&h, &format!("viewer.light.{light}.pointOfInterest")).center();
    drag(&mut h, target, target + vec2(-35.0, 20.0));
    let [position2, target2] = values(&h);
    assert_eq!(position2, position1);
    assert!(target2[0] < target0[0] && target2[1] > target0[1]);
    assert!(h.state_mut().session.undo());
    assert_eq!(values(&h), [position1, target0]);
}

#[test]
fn light_handles_only_appear_when_their_transform_can_be_edited() {
    let mut h = harness();
    let parent = layer_id(&h, "Box");
    let s = &mut h.state_mut().session;
    let light = s.execute("layer.newLight", json!({"kind": "Spot", "position": [80, 70, -120], "poi": [150, 100, 0]})).unwrap()["layer"].as_u64().unwrap();
    s.execute("prop.separateDimensions", json!({"layer": light, "value": true})).unwrap();
    s.execute("layer.select", json!({"layers": [light]})).unwrap();
    h.run_steps(3);
    let (source, target) = (format!("viewer.light.{light}.position"), format!("viewer.light.{light}.pointOfInterest"));
    assert!(h.state().auto.find(&source).is_some());

    h.state_mut().session.execute("prop.setExpression", json!({"layer": light, "path": "transform/positionX", "expression": "120"})).unwrap();
    h.run_steps(3);
    assert!(h.state().auto.find(&source).is_none());
    assert!(h.state().auto.find(&target).is_some(), "Point of Interest remains editable");

    let s = &mut h.state_mut().session;
    s.execute("prop.setExpression", json!({"layer": light, "path": "transform/positionX", "expression": ""})).unwrap();
    s.execute("layer.setSwitch", json!({"layers": [parent], "switch": "threeD", "value": true})).unwrap();
    for (path, value) in [("anchor", [0, 0, 0]), ("position", [100, 100, 0]), ("scale", [200, 100, 0])] {
        s.execute("prop.set", json!({"layer": parent, "path": format!("transform/{path}"), "value": value})).unwrap();
    }
    s.execute("layer.setParent", json!({"layers": [light], "parent": parent, "compensate": false})).unwrap();
    h.run_steps(3);
    assert!(h.state().auto.find(&format!("viewer.light.{light}")).is_some(), "the light wireframe stays visible");
    assert!(h.state().auto.find(&source).is_none());
    assert!(h.state().auto.find(&target).is_none());
}

#[test]
fn double_clicking_a_light_handle_does_not_open_the_precomp_under_it() {
    let mut s = Session::default();
    let inner = s.execute("comp.new", json!({"name": "Inner", "width": 80, "height": 80, "duration": 4})).unwrap()["comp"].as_u64().unwrap();
    let main = s.execute("comp.new", json!({"name": "Main", "width": 640, "height": 360, "duration": 4})).unwrap()["comp"].as_u64().unwrap();
    s.execute("layer.addItem", json!({"item": inner})).unwrap();
    let light = s.execute("layer.newLight", json!({"kind": "Spot", "position": [200, 100, -120], "poi": [320, 180, 0]})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.select", json!({"layers": [light]})).unwrap();
    let mut h = Harness::builder()
        .with_size(egui::vec2(1600.0, 1000.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(move |_| EffectcraftApp::new(s));
    h.run_steps(3);
    let at = rect(&h, &format!("viewer.light.{light}.pointOfInterest")).center();
    click(&mut h, at);
    click(&mut h, at);
    assert_eq!(h.state().session.active_comp_id().map(|c| c.0), Some(main));
    assert_eq!(h.state().session.state.selected_layers, vec![LayerId(light)]);
}

#[test]
fn layer_drag_snaps_to_comp_centre() {
    let mut h = harness();
    h.state_mut().session.execute("view.snapping", json!({"value": true})).unwrap();
    let box_id = h.state().session.active_comp().unwrap().layers[0].id;
    h.state_mut().session.execute("prop.set", json!({"layer": box_id.0, "path": "transform/position", "value": [100, 100, 0]})).unwrap();
    h.run_steps(2);
    let from = screen(&h, [100.0, 100.0]);
    let to = screen(&h, [323.0, 182.0]);
    drag(&mut h, from, to);
    let pos = |h: &Harness<'_, EffectcraftApp>| {
        let l = h.state().session.active_comp().unwrap().layer(box_id).unwrap().clone();
        l.props.prop("transform/position").unwrap().value.as_vec3()
    };
    let p = pos(&h);
    assert!((p[0] - 320.0).abs() < 0.01 && (p[1] - 180.0).abs() < 0.01, "{p:?}");
}

#[test]
fn dragging_the_layer_can_translate_the_entire_animated_position() {
    let mut h = harness();
    let layer = h.state().session.active_comp().unwrap().layers[0].id;
    let path = "transform/position";
    let s = &mut h.state_mut().session;
    s.execute("prefs.set", json!({"key": "composition.moveEntireMotionPath", "value": true})).unwrap();
    s.execute("view.snapping", json!({"value": false})).unwrap();
    s.execute("prop.addKey", json!({"layer": layer.0, "path": path, "time": 0.0, "value": [160.0, 120.0, 0.0]})).unwrap();
    s.execute("prop.addKey", json!({"layer": layer.0, "path": path, "time": 2.0, "value": [280.0, 180.0, 0.0]})).unwrap();
    s.execute("time.set", json!({"time": 1.0})).unwrap();
    s.execute("edit.deselectAll", json!({})).unwrap();
    h.run_steps(3);

    let position = |h: &Harness<'_, EffectcraftApp>| h.state().session.active_comp().unwrap().layer(layer).unwrap().props.prop(path).unwrap().clone();
    let before = position(&h);
    let at = before.value_at(h.state().session.time()).as_vec3();
    let from = screen(&h, [at[0] as f32 + 14.0, at[1] as f32 + 12.0]);
    let to = screen(&h, [at[0] as f32 + 54.0, at[1] as f32 + 32.0]);
    drag_while_pressed(&mut h, from, to, Default::default());

    let after = position(&h);
    assert_eq!(after.keys.len(), before.keys.len());
    for (old, new) in before.keys.iter().zip(&after.keys) {
        let [x, y, z] = old.value.as_vec3();
        let [nx, ny, nz] = new.value.as_vec3();
        assert!(((nx - x) - 40.0).abs() < 0.01 && ((ny - y) - 20.0).abs() < 0.01);
        assert_eq!((nz, new.time, new.spatial_in, new.spatial_out), (z, old.time, old.spatial_in, old.spatial_out));
    }
    // A background redraw can bump the revision without changing the project.
    h.state_mut().session.bump();
    let before_undo = screen(&h, [at[0] as f32 + 64.0, at[1] as f32 + 32.0]);
    h.input_mut().events.push(Event::PointerMoved(before_undo));
    h.step();
    for (old, new) in before.keys.iter().zip(&position(&h).keys) {
        assert!(((new.value.as_vec3()[0] - old.value.as_vec3()[0]) - 50.0).abs() < 0.01);
    }
    assert!(h.state_mut().session.undo());
    let after_undo = screen(&h, [at[0] as f32 + 80.0, at[1] as f32 + 40.0]);
    h.input_mut().events.push(Event::PointerMoved(after_undo));
    h.step();
    release(&mut h, after_undo, Default::default());
    assert_eq!(position(&h).keys, before.keys, "pointer movement after Undo must not reapply the cancelled drag");
}

#[test]
fn the_viewer_projects_a_selected_3d_layers_motion_path() {
    let mut h = harness();
    let layer = h.state().session.active_comp().unwrap().layers[0].id.0;
    let s = &mut h.state_mut().session;
    s.execute("layer.setSwitch", json!({"layers": [layer], "switch": "threeD", "value": true})).unwrap();
    s.execute("layer.select", json!({"layers": [layer]})).unwrap();
    s.execute("prop.addKey", json!({"layer": layer, "path": "transform/position", "time": 0.0, "value": [220.0, 130.0, 0.0]})).unwrap();
    s.execute("prop.addKey", json!({"layer": layer, "path": "transform/position", "time": 1.0, "value": [220.0, 130.0, 220.0]})).unwrap();
    h.run_steps(3);

    let first = rect(&h, &format!("viewer.motionPath.{layer}.0")).center();
    let last = rect(&h, &format!("viewer.motionPath.{layer}.1")).center();
    assert!(first.distance(last) > 5.0, "a change in depth projects away from the first key");
    h.state_mut().session.execute("prefs.set", json!({"key": "composition.motionPath", "value": "none"})).unwrap();
    h.run_steps(3);
    assert!(h.state().auto.find(&format!("viewer.motionPath.{layer}.0")).is_none());
}

/// #253: a dragged layer's feature nearest the pointer snaps to other layers' edges; Cmd/Ctrl
/// held during the drag turns snapping on while the Snapping checkbox is off (and off while it
/// is on), and the Tools bar's Snapping options turn Snap Edges Extended off, so an edge only
/// snaps along the layer.
#[test]
fn layer_drag_snaps_to_other_layers_edges_ctrl_toggles_and_options_apply() {
    let mut h = harness();
    let box_id = h.state().session.active_comp().unwrap().layers[0].id;
    let target = h.state_mut().session.execute("layer.newSolid", json!({"name": "Target", "color": "#20e040", "width": 100, "height": 100})).unwrap()["layer"]
        .as_u64()
        .unwrap();
    let place = |h: &mut Harness<'_, EffectcraftApp>| {
        let s = &mut h.state_mut().session;
        s.execute("prop.set", json!({"layer": target, "path": "transform/position", "value": [500, 100, 0]})).unwrap();
        s.execute("prop.set", json!({"layer": box_id.0, "path": "transform/position", "value": [100, 250, 0]})).unwrap();
        s.execute("edit.deselectAll", json!({})).unwrap();
        h.run_steps(2);
    };
    let pos = |h: &Harness<'_, EffectcraftApp>| {
        let l = h.state().session.active_comp().unwrap().layer(box_id).unwrap().clone();
        l.props.prop("transform/position").unwrap().value.as_vec3()
    };
    let ctrl = egui::Modifiers { ctrl: true, command: true, ..Default::default() };
    let drop = |h: &mut Harness<'_, EffectcraftApp>, mods: egui::Modifiers| {
        place(h);
        let (from, to) = (screen(h, [138.0, 212.0]), screen(h, [445.0, 232.0]));
        hold_drag(h, from, to, mods);
        pos(h)
    };
    let snapped = |p: [f64; 3]| (p[0] - 410.0).abs() < 0.01;
    let p = drop(&mut h, Default::default());
    assert!(!snapped(p), "fresh viewer: {p:?}");
    let p = drop(&mut h, ctrl);
    assert!(snapped(p), "Ctrl temporarily turns it on: {p:?}");
    h.state_mut().session.execute("view.snapping", json!({"value": true})).unwrap();
    let p = drop(&mut h, Default::default());
    assert!(snapped(p), "snapping checkbox on: {p:?}");
    let p = drop(&mut h, ctrl);
    assert!(!snapped(p), "Ctrl temporarily turns it off: {p:?}");
    let menu = rect(&h, "header.snappingOptions").center();
    click(&mut h, menu);
    let item = h.query_by_label("✓ Snap Edges Extended").expect("the Snapping options menu").rect().center();
    click(&mut h, item);
    assert!(!h.state().session.state.snap_features.edges_extended);
    let p = drop(&mut h, Default::default());
    assert!(!snapped(p), "edges not extended: {p:?}");
}

/// #2855: a dragged layer's edge midpoints snap to another layer's on both axes, side by side and
/// stacked, with Snap Edges Extended on and off.
#[test]
fn layer_drag_snaps_to_other_layers_midpoints() {
    let mut h = harness();
    h.state_mut().session.execute("view.snapping", json!({"value": true})).unwrap();
    let box_id = h.state().session.active_comp().unwrap().layers[0].id;
    // A 100×100 target at x 450–550, y 50–150, centre (500, 100).
    let target = h.state_mut().session.execute("layer.newSolid", json!({"name": "Target", "color": "#20e040", "width": 100, "height": 100})).unwrap()["layer"]
        .as_u64()
        .unwrap();
    // Grab the 80×80 box (at x 60–140, y 210–290) by the feature at `grab` and take that feature
    // to `to`: returns where the box's centre lands.
    let drop = |h: &mut Harness<'_, EffectcraftApp>, grab: [f32; 2], to: [f32; 2]| {
        let s = &mut h.state_mut().session;
        s.execute("prop.set", json!({"layer": target, "path": "transform/position", "value": [500, 100, 0]})).unwrap();
        s.execute("prop.set", json!({"layer": box_id.0, "path": "transform/position", "value": [100, 250, 0]})).unwrap();
        s.execute("edit.deselectAll", json!({})).unwrap();
        h.run_steps(2);
        let (from, to) = (screen(h, grab), screen(h, to));
        hold_drag(h, from, to, Default::default());
        let l = h.state().session.active_comp().unwrap().layer(box_id).unwrap().clone();
        let p = l.props.prop("transform/position").unwrap().value.as_vec3();
        [p[0], p[1]]
    };
    let near = |p: [f64; 2], x: f64, y: f64| (p[0] - x).abs() < 0.01 && (p[1] - y).abs() < 0.01;
    for extended in [true, false] {
        h.state_mut().session.execute("view.snappingOptions", json!({"edgesExtended": extended})).unwrap();
        // Side by side: the box's left midpoint onto the target's right midpoint (550, 100).
        let p = drop(&mut h, [60.5, 250.0], [553.0, 102.0]);
        assert!(near(p, 590.0, 100.0), "left to right midpoint, extended {extended}: {p:?}");
        // Stacked: the box's top midpoint onto the target's bottom midpoint (500, 150).
        let p = drop(&mut h, [100.0, 210.5], [502.0, 153.0]);
        assert!(near(p, 500.0, 190.0), "top to bottom midpoint, extended {extended}: {p:?}");
    }
}

/// #3229: a layer Shift-dragged along x past another layer's corner a few pixels off the axis
/// lines up with the corner's x and stays on the axis (it used to jump onto the corner), with
/// Snap Edges Extended on and off.
#[test]
fn shift_drag_snaps_a_layer_along_its_axis_only() {
    let mut h = harness();
    h.state_mut().session.execute("view.snapping", json!({"value": true})).unwrap();
    let box_id = h.state().session.active_comp().unwrap().layers[0].id;
    // A 100×100 target at x 450–550, y 50–150: its bottom left corner at (450, 150).
    let target = h.state_mut().session.execute("layer.newSolid", json!({"name": "Target", "color": "#20e040", "width": 100, "height": 100})).unwrap()["layer"]
        .as_u64()
        .unwrap();
    for extended in [true, false] {
        // The 80×80 box at x 60–140, y 153–233: its top right corner (140, 153) 3 px below the
        // target's corner.
        let s = &mut h.state_mut().session;
        s.execute("view.snappingOptions", json!({"edgesExtended": extended})).unwrap();
        s.execute("prop.set", json!({"layer": target, "path": "transform/position", "value": [500, 100, 0]})).unwrap();
        s.execute("prop.set", json!({"layer": box_id.0, "path": "transform/position", "value": [100, 193, 0]})).unwrap();
        s.execute("edit.deselectAll", json!({})).unwrap();
        h.run_steps(2);
        // Grab the box by that corner and Shift-drag it right (and a pixel down), the corner to
        // 2 px short of the target corner's x.
        let (from, to) = (screen(&h, [138.0, 155.0]), screen(&h, [446.0, 156.0]));
        hold_drag(&mut h, from, to, egui::Modifiers::SHIFT);
        let l = h.state().session.active_comp().unwrap().layer(box_id).unwrap().clone();
        let p = l.props.prop("transform/position").unwrap().value.as_vec3();
        assert!((p[0] - 410.0).abs() < 0.01, "the corner lines up with the target's, extended {extended}: {p:?}");
        assert!((p[1] - 193.0).abs() < 1e-6, "and the box stays on the axis, extended {extended}: {p:?}");
    }
}

#[test]
fn tool_creates_mask_draws_a_mask_on_the_selected_shape_layer() {
    let mut h = harness();
    let l = h.state_mut().session.execute("layer.newShape", json!({"kind": "rect", "size": [100, 100], "position": [320, 180]})).unwrap()["layer"]
        .as_u64()
        .unwrap();
    h.state_mut().ui.tool = Tool::Star;
    h.run_steps(2);
    assert!(h.state().auto.find("header.fill").is_some());
    let at = rect(&h, "header.createsMask").center();
    click(&mut h, at);
    assert!(h.state().session.state.shape_tool.creates_mask);
    assert!(h.state().auto.find("header.fill").is_none(), "no Fill or Stroke for masks");
    let (a, b) = (screen(&h, [100.0, 100.0]), screen(&h, [200.0, 200.0]));
    drag(&mut h, a, b);
    let layer = h.state().session.active_comp().unwrap().layer(LayerId(l)).unwrap().clone();
    let masks = layer.props.sub("masks").unwrap();
    assert_eq!(masks.groups().count(), 1, "a mask");
    assert_eq!(masks.groups().next().unwrap().get("path").unwrap().value.as_path().unwrap().vertices.len(), 10, "a star");
    assert_eq!(layer.props.sub("contents").unwrap().groups().count(), 1, "no new shape");
}

// ---- the shape tools' drag ghost

/// Run frames until the viewer's background frame has landed, so the comp is painted (and not
/// still black) before the drag begins: the ghost is then the only thing that changes.
fn settle_viewer(h: &mut Harness<'_, EffectcraftApp>) {
    for _ in 0..600 {
        h.step();
        if h.state().frames.inflight() == 0 && h.state().frames.last_ms.lock().map(|v| *v > 0.0).unwrap_or(false) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    h.run_steps(4);
}

/// Move the pointer with the button down. egui takes modifiers from the event before the press.
fn drag_while_pressed(h: &mut Harness<'_, EffectcraftApp>, from: Pos2, to: Pos2, mods: egui::Modifiers) {
    h.input_mut().events.push(Event::ModifiersChanged(mods));
    h.input_mut().events.push(Event::PointerMoved(from));
    h.input_mut().events.push(Event::PointerButton { pos: from, button: egui::PointerButton::Primary, pressed: true, modifiers: mods });
    h.step();
    for i in 1..=8 {
        h.input_mut().events.push(Event::PointerMoved(from + (to - from) * (i as f32 / 8.0)));
        h.step();
    }
}

/// Capture the frame the user sees with the drag still in progress.
fn mid_drag(h: &mut Harness<'_, EffectcraftApp>, from: Pos2, to: Pos2, mods: egui::Modifiers) -> image::RgbaImage {
    drag_while_pressed(h, from, to, mods);
    h.render_serialized().expect("the mid-drag frame")
}

/// Release the button where the drag left it.
fn release(h: &mut Harness<'_, EffectcraftApp>, at: Pos2, mods: egui::Modifiers) {
    h.input_mut().events.push(Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed: false, modifiers: mods });
    h.run_steps(2);
}

/// The pixel at a comp point of a rendered frame.
fn px_at(img: &image::RgbaImage, h: &Harness<'_, EffectcraftApp>, p: [f32; 2]) -> [u8; 3] {
    let s = screen(h, p);
    let p = img.get_pixel(s.x.round() as u32, s.y.round() as u32).0;
    [p[0], p[1], p[2]]
}

/// How different two pixels are, summed over the channels.
fn delta(a: [u8; 3], b: [u8; 3]) -> u32 {
    (0..3).map(|i| (a[i] as i32 - b[i] as i32).unsigned_abs()).sum()
}

/// The Tools-bar Fill as bytes, the colour a filled ghost carries.
fn fill_rgb(h: &Harness<'_, EffectcraftApp>) -> [u8; 3] {
    let c = h.state().session.state.shape_tool.fill.color;
    std::array::from_fn(|i| (c[i].clamp(0.0, 1.0) * 255.0).round() as u8)
}

/// The shape tools show the shape they will draw under the cursor while the drag is still going:
/// filled with the Tools bar's Fill, so it reads at any zoom where the 1 px outline it replaces was
/// invisible, and in the tool's own form — only the Rectangle fills the corner of the box.
#[test]
fn shape_drag_ghost_shows_the_tools_own_shape_while_dragging() {
    let (from, to) = ([140.0, 100.0], [400.0, 300.0]);
    let centre = [270.0, 200.0];
    let corner = [144.0, 104.0];
    let mut h = harness();
    for (tool, fills_corner) in [(Tool::Rectangle, true), (Tool::RoundedRect, false), (Tool::Ellipse, false), (Tool::Polygon, false), (Tool::Star, false)] {
        h.state_mut().ui.tool = tool;
        settle_viewer(&mut h);
        let (a, b) = (screen(&h, from), screen(&h, to));
        let before = h.render_serialized().expect("the frame before the drag");
        let mid = mid_drag(&mut h, a, b, egui::Modifiers::default());
        let fill = fill_rgb(&h);

        let was = px_at(&before, &h, centre);
        let now = px_at(&mid, &h, centre);
        assert!(delta(was, now) > 30, "{tool:?}: no ghost drawn mid-drag ({was:?} → {now:?})");
        assert!(delta(now, fill) < delta(was, fill), "{tool:?}: the ghost is not the Fill colour ({now:?} vs {was:?})");

        let was_c = px_at(&before, &h, corner);
        let now_c = px_at(&mid, &h, corner);
        assert_eq!(delta(was_c, now_c) > 30, fills_corner, "{tool:?}: the ghost is not drawn in its own shape");

        release(&mut h, b, egui::Modifiers::default());
        h.state_mut().session.execute("edit.undo", json!({})).unwrap();
    }
}

/// The ghost and the shape the release commits share one normalisation, so nothing it shows is a
/// lie: Shift squares the box and Ctrl/Cmd draws it from the press point (as in After Effects), both live.
#[test]
fn shape_drag_ghost_normalises_the_same_way_as_the_release() {
    let from = [140.0f64, 100.0];
    let to = [400.0f64, 260.0];
    let mut h = harness();
    for (mods, centre, size) in [
        (egui::Modifiers::default(), [270.0, 180.0], [260.0, 160.0]),
        (egui::Modifiers::SHIFT, [270.0, 230.0], [260.0, 260.0]),
        (egui::Modifiers::COMMAND, [140.0, 100.0], [520.0, 320.0]),
        (egui::Modifiers { shift: true, ..egui::Modifiers::COMMAND }, [140.0, 100.0], [520.0, 520.0]),
    ] {
        h.state_mut().ui.tool = Tool::Ellipse;
        settle_viewer(&mut h);
        let (a, b) = (screen(&h, from.map(|v| v as f32)), screen(&h, to.map(|v| v as f32)));
        let before = h.render_serialized().expect("the frame before the drag");
        let mid = mid_drag(&mut h, a, b, mods);
        let on = [centre[0] as f32 + size[0] as f32 / 4.0, centre[1] as f32 + size[1] as f32 / 4.0];
        assert!(delta(px_at(&before, &h, on), px_at(&mid, &h, on)) > 30, "{mods:?}: the ghost is not where it will land");
        release(&mut h, b, mods);

        let comp = h.state().session.active_comp().unwrap().clone();
        let layer = comp.layers.first().expect("a new shape layer").clone();
        assert!(matches!(layer.source, effectcraft_engine::project::LayerSource::Shape), "{mods:?}: no shape layer");
        let at = layer.transform().unwrap().get("position").unwrap().value.components();
        assert!((at[0] - centre[0]).abs() < 1.0 && (at[1] - centre[1]).abs() < 1.0, "{mods:?}: at {at:?}, not {centre:?}");
        let group = layer.props.sub("contents").unwrap().groups().next().unwrap().clone();
        let path = group.sub("contents").unwrap().sub("ellipse").unwrap();
        let s = path.get("size").unwrap().value.components();
        assert!((s[0] - size[0]).abs() < 1.0 && (s[1] - size[1]).abs() < 1.0, "{mods:?}: sized {s:?}, not {size:?}");
        h.state_mut().session.execute("edit.undo", json!({})).unwrap();
    }
}

#[test]
fn shape_drag_ghost_shows_where_the_shape_will_land() {
    let (from, to) = ([140.0, 100.0], [400.0, 300.0]);
    let centre = [270.0, 200.0];

    let mut h = harness();
    h.state_mut().ui.tool = Tool::Ellipse;
    settle_viewer(&mut h);
    let (a, b) = (screen(&h, from), screen(&h, to));
    let shape_mid = mid_drag(&mut h, a, b, egui::Modifiers::default());
    let shape_px = px_at(&shape_mid, &h, centre);
    release(&mut h, b, egui::Modifiers::default());

    let mut h = harness();
    let plate = h.state().session.active_comp().unwrap().layers.iter().find(|l| l.name == "Box").unwrap().id;
    h.state_mut().session.execute("layer.select", json!({"layers": [plate.0]})).unwrap();
    h.state_mut().ui.tool = Tool::Ellipse;
    settle_viewer(&mut h);
    let (a, b) = (screen(&h, from), screen(&h, to));
    let mask_mid = mid_drag(&mut h, a, b, egui::Modifiers::default());
    let mask_px = px_at(&mask_mid, &h, centre);
    assert!(delta(mask_px, shape_px) > 20, "a mask ghost must not look like the shape ghost ({mask_px:?} vs {shape_px:?})");
    release(&mut h, b, egui::Modifiers::default());
    let comp = h.state().session.active_comp().unwrap();
    assert_eq!(comp.layer(plate).unwrap().props.sub("masks").unwrap().groups().count(), 1, "the drag drew a mask");
}

/// Dragging a layer moves its picture while the button is still down. Every pointer move replaces
/// the comp's content identity, so the exact frame on screen is re-rendered at every step: waiting
/// for it would freeze the viewer on the last completed frame for the whole drag.
#[test]
fn a_layer_drag_moves_the_picture_while_the_button_is_down() {
    let mut h = harness();
    let box_ = h.state().session.active_comp().unwrap().layers.iter().find(|l| l.name == "Box").unwrap().id;
    h.state_mut().session.execute("layer.select", json!({"layers": [box_.0]})).unwrap();
    settle_viewer(&mut h);
    let from = screen(&h, [320.0, 180.0]);
    let to = screen(&h, [520.0, 180.0]);
    h.input_mut().events.push(Event::PointerMoved(from));
    h.input_mut().events.push(Event::PointerButton { pos: from, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() });
    h.step();
    let plate = px_at(&h.render_serialized().unwrap(), &h, [440.0, 200.0]);

    let mut moved = false;
    for i in 1..=40 {
        let p = from + (to - from) * (i as f32 / 40.0);
        h.input_mut().events.push(Event::PointerMoved(p));
        h.step();
        std::thread::sleep(std::time::Duration::from_millis(15));
        if i >= 30 {
            let at = px_at(&h.render_serialized().expect("mid-drag frame"), &h, [320.0 + 200.0 * (i as f32 / 40.0) - 30.0, 200.0]);
            if delta(at, plate) > 30 {
                moved = true;
                break;
            }
        }
    }
    assert!(moved, "the layer's pixels did not follow the pointer while the button was down");
    h.input_mut().events.push(Event::PointerButton { pos: to, button: egui::PointerButton::Primary, pressed: false, modifiers: Default::default() });
    h.run_steps(2);
}

/// Clicking the word "Fill" opens Fill Options: a radial gradient in Multiply at 40% paints the
/// next shape drawn (#227).
#[test]
fn fill_options_paint_the_next_shape() {
    let mut h = harness();
    h.state_mut().ui.tool = Tool::Ellipse;
    h.run_steps(2);
    let at = rect(&h, "header.fillOptions").center();
    click(&mut h, at);
    let at = rect(&h, "header.fillOptions.radial").center();
    click(&mut h, at);
    let at = rect(&h, "header.fillOptions.blend").center();
    click(&mut h, at);
    let at = h.get_by_label("Multiply").rect().center();
    click(&mut h, at);
    let at = rect(&h, "header.fillOptions.opacity").center();
    click(&mut h, at);
    h.input_mut().events.push(Event::Text("40".into()));
    h.step();
    h.input_mut().events.push(Event::Key { key: egui::Key::Enter, physical_key: None, pressed: true, repeat: false, modifiers: Default::default() });
    h.run_steps(2);
    let fill = h.state().session.state.shape_tool.fill.clone();
    assert_eq!((fill.kind, fill.blend, fill.opacity), (PaintKind::Radial, effectcraft_engine::color::BlendMode::Multiply, 40.0));
    h.input_mut().events.push(Event::Key { key: egui::Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: Default::default() });
    h.run_steps(3);
    assert!(h.state().auto.find("header.fillOptions.radial").is_none(), "closed");
    let (a, b) = (screen(&h, [100.0, 100.0]), screen(&h, [220.0, 160.0]));
    drag(&mut h, a, b);
    let layer = h.state().session.active_comp().unwrap().layers[0].clone();
    let g = layer.props.sub("contents").unwrap().groups().next().unwrap().sub("contents").unwrap().clone();
    assert_eq!(g.groups().map(|x| x.match_id.as_str()).collect::<Vec<_>>(), ["ellipse", "gfill"]);
    let gfill = g.groups().find(|x| x.match_id == "gfill").unwrap();
    let multiply = effectcraft_engine::color::BlendMode::ALL.iter().position(|m| *m == effectcraft_engine::color::BlendMode::Multiply).unwrap() as u32;
    assert_eq!(gfill.get("type").unwrap().value, effectcraft_keyframe::Value::Enum(1));
    assert_eq!(gfill.get("blend").unwrap().value, effectcraft_keyframe::Value::Enum(multiply));
    assert_eq!(gfill.get("opacity").unwrap().value.as_f64(), 40.0);
}

/// With a shape layer selected, Fill Options' None switches its fill off and Solid Color turns
/// it back on, and the Fill swatch shows the layer's kind (#732).
#[test]
fn fill_options_change_the_selected_shape_layer() {
    let mut h = harness();
    let l = h.state_mut().session.execute("layer.newShape", json!({"kind": "rect", "size": [100, 100], "position": [320, 180]})).unwrap()["layer"]
        .as_u64()
        .unwrap();
    h.run_steps(2);
    let fill_on = |h: &Harness<'_, EffectcraftApp>| {
        let layer = h.state().session.active_comp().unwrap().layer(LayerId(l)).unwrap().clone();
        layer.props.group("contents/group/contents/fill").unwrap().enabled
    };
    assert!(fill_on(&h));
    for (kind, on) in [("none", false), ("solid", true)] {
        let at = rect(&h, "header.fillOptions").center();
        click(&mut h, at);
        let at = rect(&h, &format!("header.fillOptions.{kind}")).center();
        click(&mut h, at);
        h.input_mut().events.push(Event::Key { key: egui::Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: Default::default() });
        h.run_steps(3);
        assert_eq!(fill_on(&h), on, "{kind}");
        assert_eq!(h.state().session.state.shape_tool.fill.kind.id(), kind);
    }
}

/// #1220: path tools hide the layer transform box, while path vertices remain editable.
#[test]
fn path_editing_hides_layer_bounds_and_keeps_corner_vertices_editable() {
    for mask in [false, true] {
        let mut h = harness();
        let vertices = [[200.0, 100.0], [400.0, 100.0], [400.0, 260.0], [200.0, 260.0]];
        let (layer, uid, kind) = if mask {
            let layer = layer_id(&h, "Plate");
            h.state_mut().session.execute("layer.select", json!({"layers": [layer]})).unwrap();
            let r = h
                .state_mut()
                .session
                .execute("mask.new", json!({"layer": layer, "vertices": vertices, "outTangents": [[40, 0], [0, 0], [0, 0], [0, 0]], "closed": true}))
                .unwrap();
            (layer, r["mask"].as_u64().unwrap(), "mask")
        } else {
            let r = h.state_mut().session.execute("shape.newPath", json!({"vertices": vertices, "outTangents": [[40, 0], [0, 0], [0, 0], [0, 0]], "closed": true, "fill": false, "stroke": "#ffffff", "strokeWidth": 4})).unwrap();
            (r["layer"].as_u64().unwrap(), r["path"].as_u64().unwrap(), "shapePath")
        };
        h.state_mut().session.state.selected_vertices.clear();
        h.run_steps(2);
        let handle = format!("viewer.handle.{layer}.0");
        assert!(h.state().auto.find(&handle).is_some(), "ordinary layer selection has transform handles (mask={mask})");
        for tool in [Tool::Pen, Tool::PenAdd, Tool::PenDelete, Tool::PenConvert, Tool::MaskFeather] {
            h.state_mut().ui.tool = tool;
            h.run_steps(2);
            assert!(h.state().auto.find(&handle).is_none(), "{tool:?}: hide the layer box");
            assert!(h.state().auto.find(&format!("viewer.{kind}.{uid}.vertex.0")).is_some(), "{tool:?}: keep the path point");
        }
        h.state_mut().ui.tool = Tool::Selection;
        h.run_steps(2);
        let vertex = format!("viewer.{kind}.{uid}.vertex.0");
        let from = rect(&h, &vertex).center();
        click(&mut h, from);
        h.run_steps(2); // The automation registry also keeps the preceding frame's elements.
        assert!(h.state().auto.find(&handle).is_none(), "selecting a vertex starts path editing (mask={mask})");
        let position = h.state().session.active_comp().unwrap().layer(LayerId(layer)).unwrap().props.prop("transform/position").unwrap().value.clone();
        let path = |h: &Harness<'_, EffectcraftApp>| {
            h.state()
                .session
                .active_comp()
                .unwrap()
                .layer(LayerId(layer))
                .unwrap()
                .props
                .find_group(uid)
                .unwrap()
                .get("path")
                .unwrap()
                .value
                .as_path()
                .unwrap()
                .clone()
        };
        let before = path(&h);
        drag(&mut h, from, from + vec2(15.0, 12.0));
        assert_ne!(path(&h).vertices[0], before.vertices[0], "the corner vertex can still be moved");
        assert_eq!(path(&h).vertices[1..], before.vertices[1..]);
        assert_eq!(h.state().session.active_comp().unwrap().layer(LayerId(layer)).unwrap().props.prop("transform/position").unwrap().value, position);
        h.state_mut().session.execute("edit.undo", json!({})).unwrap();
        h.run_steps(2);
        assert_eq!(path(&h), before, "moving the vertex undoes in one step");
        let z = rect(&h, "viewer.comp").width() / 640.0;
        let tangent = rect(&h, &vertex).center() + vec2(40.0 * z, 0.0);
        drag(&mut h, tangent, tangent + vec2(0.0, 20.0));
        assert_ne!(path(&h).out_tangents[0], before.out_tangents[0], "the Bézier handle is still editable");
        assert_eq!(path(&h).vertices, before.vertices, "a tangent drag does not move the path points");
        h.state_mut().session.execute("edit.undo", json!({})).unwrap();
        h.run_steps(2);
        assert_eq!(path(&h), before, "the tangent drag undoes in one step");
        h.state_mut().ui.tool = Tool::Rotate;
        h.run_steps(2);
        assert!(h.state().auto.find(&handle).is_some(), "a layer transform tool restores the box");
        h.state_mut().ui.tool = Tool::Selection;
        h.state_mut().session.state.selected_vertices.clear();
        h.run_steps(2);
        assert!(h.state().auto.find(&handle).is_some(), "ending vertex selection restores the box");
    }
}

/// #1769: the eye hides a layer's pixels, not the controls of a selected AV layer: a hidden shape
/// layer keeps its transform box, anchor and shape path, and its handles still scale it.
#[test]
fn hidden_shape_layer_keeps_its_controls_and_can_still_scale() {
    let mut h = harness();
    let (layer, path) = {
        let r = h
            .state_mut()
            .session
            .execute(
                "shape.newPath",
                json!({
                    "vertices": [[200.0, 100.0], [400.0, 100.0], [400.0, 260.0], [200.0, 260.0]],
                    "closed": true,
                    "fill": false,
                    "stroke": "#ffffff",
                    "strokeWidth": 4
                }),
            )
            .unwrap();
        (r["layer"].as_u64().unwrap(), r["path"].as_u64().unwrap())
    };
    h.state_mut().session.execute("layer.select", json!({"layers": [layer]})).unwrap();
    h.state_mut().session.state.selected_vertices.clear();
    h.state_mut().session.execute("layer.setSwitch", json!({"layers": [layer], "switch": "video", "value": false})).unwrap();
    h.run_steps(2);
    let shown = h.state().session.active_comp().unwrap().layer(LayerId(layer)).unwrap().clone();
    assert!(!shown.switches.video);
    assert!(shown.source.is_av());
    assert_eq!(h.state().session.state.selected_layers, vec![LayerId(layer)]);
    assert!(h.state().auto.find(&format!("viewer.handle.{layer}.0")).is_some(), "a hidden shape keeps its transform box");
    assert!(h.state().auto.find(&format!("viewer.anchor.{layer}")).is_some(), "and its anchor");
    assert!(h.state().auto.find(&format!("viewer.shapePath.{path}.vertex.0")).is_some(), "and its shape path");
    let scale = |h: &Harness<'_, EffectcraftApp>| {
        h.state().session.active_comp().unwrap().layer(LayerId(layer)).unwrap().props.prop("transform/scale").unwrap().value.as_vec3()
    };
    let before = scale(&h);
    let from = rect(&h, &format!("viewer.handle.{layer}.5")).center();
    drag(&mut h, from, from + vec2(24.0, 0.0));
    assert_ne!(scale(&h), before, "a hidden layer's handle still scales it");
}

/// #1964: Shift-dragging a selected mask vertex keeps it to the axis it moves along most, as a
/// Shift-dragged layer does; without Shift it moves freely.
#[test]
fn shift_drag_keeps_a_mask_vertex_to_one_axis() {
    let mut h = harness();
    let plate = layer_id(&h, "Plate");
    let corners = [[100.0, 60.0], [500.0, 60.0], [500.0, 300.0], [100.0, 300.0]];
    let mask = {
        let s = &mut h.state_mut().session;
        s.execute("layer.select", json!({"layers": [plate]})).unwrap();
        let m = s.execute("mask.new", json!({"layer": plate, "vertices": corners, "closed": true})).unwrap()["mask"].as_u64().unwrap();
        s.execute("mask.selectVertices", json!({"vertices": [{"layer": plate, "mask": m, "index": 0}]})).unwrap();
        m
    };
    h.run_steps(2);
    let vertex = format!("viewer.mask.{mask}.vertex.0");
    let before = mask_path(&h, "Plate").vertices[0];
    let from = rect(&h, &vertex).center();
    drag_path(&mut h, &[from, from + vec2(30.0, 8.0)], egui::Modifiers::SHIFT);
    let shifted = mask_path(&h, "Plate").vertices[0];
    assert!(shifted[0] > before[0], "it moved along x: {before:?} -> {shifted:?}");
    assert_eq!(shifted[1], before[1], "and not along y");
    let from = rect(&h, &vertex).center();
    drag_path(&mut h, &[from, from + vec2(30.0, 8.0)], egui::Modifiers::NONE);
    let free = mask_path(&h, "Plate").vertices[0];
    assert!(free[0] > shifted[0] && free[1] > shifted[1], "without Shift both axes move: {shifted:?} -> {free:?}");
}

/// #3229: a mask vertex Shift-dragged along x past another layer's corner a few pixels off the
/// axis lines up with the corner's x and stays on the axis (it used to jump onto the corner).
#[test]
fn shift_drag_snaps_a_mask_vertex_along_its_axis_only() {
    let mut h = harness();
    h.state_mut().session.execute("view.snapping", json!({"value": true})).unwrap();
    let plate = layer_id(&h, "Plate");
    // The Box (80×80 at the comp centre) has its top left corner at (280, 140); the mask's first
    // vertex starts 3 px below that row.
    let corners = [[200.0, 143.0], [240.0, 100.0], [240.0, 60.0], [200.0, 60.0]];
    let mask = {
        let s = &mut h.state_mut().session;
        s.execute("layer.select", json!({"layers": [plate]})).unwrap();
        let m = s.execute("mask.new", json!({"layer": plate, "vertices": corners, "closed": true})).unwrap()["mask"].as_u64().unwrap();
        s.execute("mask.selectVertices", json!({"vertices": [{"layer": plate, "mask": m, "index": 0}]})).unwrap();
        m
    };
    h.run_steps(2);
    // Shift-drag it right (and a pixel down) to 2 px short of the corner's x.
    let from = rect(&h, &format!("viewer.mask.{mask}.vertex.0")).center();
    let to = from + (screen(&h, [278.0, 144.0]) - screen(&h, [200.0, 143.0]));
    drag_path(&mut h, &[from, to], egui::Modifiers::SHIFT);
    let v = mask_path(&h, "Plate").vertices[0];
    assert!((v[0] - 280.0).abs() < 0.01, "the vertex lines up with the corner: {v:?}");
    assert!((v[1] - 143.0).abs() < 1e-6, "and stays on the axis: {v:?}");
}

/// #999: a mask vertex dragged against the edge of the Composition panel pans the view, and the
/// vertex keeps moving while the pointer is held there, as in After Effects.
#[test]
fn a_vertex_held_at_the_viewer_edge_pans_the_view() {
    let mut h = harness();
    let plate = layer_id(&h, "Plate");
    let corners = [[100.0, 60.0], [500.0, 60.0], [500.0, 300.0], [100.0, 300.0]];
    let mask = {
        let s = &mut h.state_mut().session;
        s.execute("layer.select", json!({"layers": [plate]})).unwrap();
        let m = s.execute("mask.new", json!({"layer": plate, "vertices": corners, "closed": true})).unwrap()["mask"].as_u64().unwrap();
        s.execute("mask.selectVertices", json!({"vertices": [{"layer": plate, "mask": m, "index": 0}]})).unwrap();
        m
    };
    h.run_steps(2);
    let pan0 = h.state().ui.viewer.pan;
    let from = rect(&h, &format!("viewer.mask.{mask}.vertex.0")).center();
    let edge = pos2(2.0, from.y);
    h.input_mut().events.push(Event::PointerMoved(from));
    h.input_mut().events.push(Event::PointerButton { pos: from, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() });
    h.step();
    for i in 1..=6 {
        h.input_mut().events.push(Event::PointerMoved(from + (edge - from) * (i as f32 / 6.0)));
        h.step();
    }
    let reached = mask_path(&h, "Plate").vertices[0];
    for _ in 0..20 {
        h.step();
    }
    h.input_mut().events.push(Event::PointerButton { pos: edge, button: egui::PointerButton::Primary, pressed: false, modifiers: Default::default() });
    h.run_steps(2);
    let pan = h.state().ui.viewer.pan;
    assert!(pan[0] > pan0[0] && pan[1] == pan0[1], "the view panned right to show more on the left: {pan0:?} -> {pan:?}");
    let after = mask_path(&h, "Plate").vertices[0];
    assert!(after[0] < reached[0], "the vertex kept moving left with the view: {reached:?} -> {after:?}");
    // Back inside the view, nothing pans.
    let still = h.state().ui.viewer.pan;
    let mid = rect(&h, "viewer.comp").center();
    drag(&mut h, mid, mid + vec2(5.0, 0.0));
    assert_eq!(h.state().ui.viewer.pan, still);
}

/// #1769: a hidden masked layer keeps its mask path and vertices, and they remain editable.
#[test]
fn hidden_masked_layer_keeps_its_mask_path_editable() {
    let mut h = harness();
    let plate = layer_id(&h, "Plate");
    let corners = [[100.0, 60.0], [500.0, 60.0], [500.0, 300.0], [100.0, 300.0]];
    let mask = {
        let s = &mut h.state_mut().session;
        s.execute("layer.select", json!({"layers": [plate]})).unwrap();
        let m = s.execute("mask.new", json!({"layer": plate, "vertices": corners, "closed": true})).unwrap()["mask"].as_u64().unwrap();
        s.state.selected_vertices.clear();
        s.execute("layer.setSwitch", json!({"layers": [plate], "switch": "video", "value": false})).unwrap();
        m
    };
    h.run_steps(2);
    let vertex = format!("viewer.mask.{mask}.vertex.0");
    assert!(h.state().auto.find(&vertex).is_some(), "and its mask path");
    let before = mask_path(&h, "Plate");
    let from = rect(&h, &vertex).center();
    drag(&mut h, from, from + vec2(15.0, 12.0));
    let after = mask_path(&h, "Plate");
    assert_ne!(after.vertices[0], before.vertices[0], "the hidden layer's mask vertex can still be moved");
    assert_eq!(after.vertices[1..], before.vertices[1..]);
}

#[test]
fn path_tools_keep_bounds_on_layers_without_visible_paths() {
    let mut h = harness();
    let layer = layer_id(&h, "Box");
    h.state_mut().session.execute("layer.select", json!({"layers": [layer]})).unwrap();
    h.state_mut().ui.tool = Tool::Pen;
    h.run_steps(2);
    let handle = format!("viewer.handle.{layer}.0");
    assert!(h.state().auto.find(&handle).is_some(), "a layer without a path keeps its box");
    h.state_mut().session.execute("mask.new", json!({"layer": layer, "vertices": [[0, 0], [80, 0], [80, 80]], "closed": true})).unwrap();
    h.run_steps(2);
    assert!(h.state().auto.find(&handle).is_none());
    h.state_mut().ui.viewer.show_masks = false;
    h.run_steps(2);
    assert!(h.state().auto.find(&handle).is_some(), "hidden paths do not suppress the layer controls");
}

#[test]
fn shape_pen_draws_a_closed_shape_layer() {
    let mut h = harness();
    h.state_mut().ui.tool = Tool::Pen;
    h.run_steps(2);
    let n0 = h.state().session.active_comp().unwrap().layers.len();
    for p in [[200.0, 100.0], [400.0, 120.0], [300.0, 260.0], [200.0, 100.0]] {
        let at = screen(&h, p);
        click(&mut h, at);
    }
    let comp = h.state().session.active_comp().unwrap().clone();
    assert_eq!(comp.layers.len(), n0 + 1);
    let l = &comp.layers[0];
    assert!(matches!(l.source, effectcraft_engine::project::LayerSource::Shape));
    let g = l.props.sub("contents").unwrap().groups().next().unwrap();
    assert_eq!(g.name, "Shape 1");
    let path = g.sub("contents").unwrap().groups().next().unwrap();
    let sp = path.get("path").unwrap().value.as_path().unwrap().clone();
    assert_eq!(sp.vertices.len(), 3);
    assert!(sp.closed);
    assert!((sp.vertices[0][0] - (200.0 - 320.0)).abs() < 1.5, "{:?}", sp.vertices);
    h.state_mut().ui.tool = Tool::PenAdd;
    h.run_steps(2);
    let at = screen(&h, [300.0, 110.0]);
    click(&mut h, at);
    let comp = h.state().session.active_comp().unwrap().clone();
    let sp = comp.layers[0]
        .props
        .sub("contents")
        .unwrap()
        .groups()
        .next()
        .unwrap()
        .sub("contents")
        .unwrap()
        .groups()
        .next()
        .unwrap()
        .get("path")
        .unwrap()
        .value
        .as_path()
        .unwrap()
        .clone();
    assert_eq!(sp.vertices.len(), 4);
}

/// Fit New Layers to Work Area with the playhead past the work area: the Pen's new shape layer
/// spans the work area and the playhead moves into it, so the path and its vertex controls show
/// and the closing click lands.
#[test]
fn pen_draws_on_a_layer_fitted_to_the_work_area_past_the_playhead() {
    let mut h = harness();
    let s = &mut h.state_mut().session;
    s.execute("prefs.set", json!({"key": "general.fitNewLayersToWorkArea", "value": true})).unwrap();
    s.execute("comp.workArea", json!({"start": 1, "end": 2})).unwrap();
    s.set_time(effectcraft_engine::time::Tick::from_seconds_f64(3.0));
    h.state_mut().ui.tool = Tool::Pen;
    h.run_steps(2);
    let n0 = h.state().session.active_comp().unwrap().layers.len();
    for p in [[200.0, 100.0], [400.0, 120.0], [300.0, 260.0]] {
        let at = screen(&h, p);
        click(&mut h, at);
    }
    let l = h.state().session.active_comp().unwrap().layers[0].clone();
    let t = h.state().session.time();
    assert!(l.in_point <= t && t < l.out_point, "the playhead is on the new layer: {t:?} in {:?}..{:?}", l.in_point, l.out_point);
    assert_eq!((l.in_point.seconds().round(), l.out_point.seconds().round()), (1.0, 2.0), "the layer keeps the work area");
    let path = l.props.sub("contents").unwrap().groups().next().unwrap().sub("contents").unwrap().groups().next().unwrap().clone();
    assert!(h.state().auto.find(&format!("viewer.shapePath.{}.vertex.0", path.uid)).is_some(), "the Pen's vertex controls show");
    let at = screen(&h, [200.0, 100.0]);
    click(&mut h, at);
    let comp = h.state().session.active_comp().unwrap().clone();
    assert_eq!(comp.layers.len(), n0 + 1);
    let sp = comp.layers[0].props.find_group(path.uid).unwrap().get("path").unwrap().value.as_path().unwrap().clone();
    assert_eq!(sp.vertices.len(), 3);
    assert!(sp.closed, "the click on the first vertex closes the path");
}

/// The harness with the Box layer selected and its Position keyed from (100, 100) at 0 s to `end`
/// at 2 s, so its motion path shows, and the playhead at `at` s. Snapping is off so a keyframe drag
/// ends where the pointer does, not on a nearby edge or centre.
fn box_with_motion_path(end: [f64; 2], at: f64) -> (Harness<'static, EffectcraftApp>, LayerId) {
    let mut h = harness();
    let box_id: LayerId = h.state().session.active_comp().unwrap().layers[0].id;
    let s = &mut h.state_mut().session;
    s.execute("layer.select", json!({"layers": [box_id.0]})).unwrap();
    s.execute("prop.addKey", json!({"layer": box_id.0, "path": "transform/position", "time": 0.0, "value": [100, 100, 0]})).unwrap();
    s.execute("prop.addKey", json!({"layer": box_id.0, "path": "transform/position", "time": 2.0, "value": [end[0], end[1], 0.0]})).unwrap();
    s.execute("view.snapping", json!({"value": false})).unwrap();
    s.set_time(effectcraft_engine::time::Tick::from_seconds_f64(at));
    (h, box_id)
}

#[test]
fn motion_path_key_drag_edits_that_key() {
    let (mut h, box_id) = box_with_motion_path([500.0, 100.0], 1.0);
    h.run_steps(3);
    assert!(h.state().auto.find(&format!("viewer.motionPath.{}.1", box_id.0)).is_some());
    let from = screen(&h, [500.0, 100.0]);
    let to2 = screen(&h, [500.0, 300.0]);
    drag(&mut h, from, to2);
    let l = h.state().session.active_comp().unwrap().layer(box_id).unwrap().clone();
    let k = &l.props.prop("transform/position").unwrap().keys;
    let v1 = k[1].value.as_vec3();
    assert!((v1[1] - 300.0).abs() < 2.0 && (v1[0] - 500.0).abs() < 2.0, "{v1:?}");
    assert_eq!(k[0].value.as_vec3(), [100.0, 100.0, 0.0]);
}

/// Select every key of the given properties of `layer` (match paths, e.g. `transform/position`).
fn select_keys_of(h: &mut Harness<'_, EffectcraftApp>, layer: LayerId, paths: &[&str]) {
    select_keys_of_layers(h, &[layer], paths);
}

/// [`select_keys_of`] for several layers at once.
fn select_keys_of_layers(h: &mut Harness<'_, EffectcraftApp>, layers: &[LayerId], paths: &[&str]) {
    let comp = h.state().session.active_comp().unwrap().clone();
    let mut entries = vec![];
    for layer in layers {
        let props = &comp.layer(*layer).unwrap().props;
        for path in paths {
            let p = props.prop(path).unwrap_or_else(|| panic!("no {path}"));
            entries.extend(p.keys.iter().map(|k| json!({"layer": layer.0, "prop": p.uid, "time": k.time.seconds()})));
        }
    }
    h.state_mut().session.execute("keys.select", json!({"keys": entries})).unwrap();
    h.run_steps(2);
}

/// #4156: with all Position keys of a motion path selected, dragging one of them moves every one of
/// them by the same offset, as in After Effects. A selected key of another property (Scale) stays,
/// and dragging a key that is not selected still moves only that key.
#[test]
fn dragging_a_selected_motion_path_key_moves_all_selected_position_keys() {
    let (mut h, box_id) = box_with_motion_path([500.0, 100.0], 1.0);
    let s = &mut h.state_mut().session;
    s.execute("prop.addKey", json!({"layer": box_id.0, "path": "transform/position", "time": 1.0, "value": [300, 250, 0]})).unwrap();
    s.execute("prop.addKey", json!({"layer": box_id.0, "path": "transform/scale", "time": 0.0, "value": [100, 100, 100]})).unwrap();
    s.execute("prop.addKey", json!({"layer": box_id.0, "path": "transform/scale", "time": 2.0, "value": [150, 150, 100]})).unwrap();
    let position = |h: &Harness<'_, EffectcraftApp>, path: &str| -> Vec<[f64; 3]> {
        let l = h.state().session.active_comp().unwrap().layer(box_id).unwrap().clone();
        l.props.prop(path).unwrap().keys.iter().map(|k| k.value.as_vec3()).collect()
    };
    h.run_steps(3);
    let before = position(&h, "transform/position");
    assert_eq!(before.len(), 3);
    let scale_before = position(&h, "transform/scale");
    select_keys_of(&mut h, box_id, &["transform/position", "transform/scale"]);
    let (from, to) = (screen(&h, [500.0, 100.0]), screen(&h, [540.0, 220.0]));
    drag(&mut h, from, to);
    let after = position(&h, "transform/position");
    for (i, (b, a)) in before.iter().zip(&after).enumerate() {
        assert!((a[0] - b[0] - 40.0).abs() < 2.0 && (a[1] - b[1] - 120.0).abs() < 2.0, "Position key {i} moved from {b:?} to {a:?}, not by (40, 120)");
        assert_eq!(a[2], b[2], "Position key {i} keeps its Z");
    }
    assert_eq!(position(&h, "transform/scale"), scale_before, "the Scale keys are not Position keys");
    // Only the grabbed key moves when it is not part of the selection.
    select_keys_of(&mut h, box_id, &["transform/scale"]);
    let (from, to) = (screen(&h, [540.0, 220.0]), screen(&h, [540.0, 100.0]));
    drag(&mut h, from, to);
    let last = position(&h, "transform/position");
    assert!((last[2][1] - before[2][1]).abs() < 2.0, "the grabbed key moved: {:?}", last[2]);
    assert_eq!(last[..2], after[..2], "the keys outside the selection stay");
}

/// #4156: the keys of a child layer follow in comp space: under a parent rotated by 90 degrees the
/// stored offset is the drag offset turned back by that rotation, equal for every selected key, and
/// one undo restores them all.
#[test]
fn selected_motion_path_keys_under_a_rotated_parent_follow_the_pointer_and_undo_together() {
    let (mut h, box_id) = box_with_motion_path([500.0, 100.0], 1.0);
    let plate = layer_id(&h, "Plate");
    let s = &mut h.state_mut().session;
    s.execute("prop.set", json!({"layer": plate, "path": "transform/rotation", "value": 90})).unwrap();
    s.execute("layer.setParent", json!({"layers": [box_id.0], "parent": plate, "compensate": false})).unwrap();
    s.execute("prop.addKey", json!({"layer": box_id.0, "path": "transform/position", "time": 1.0, "value": [300, 250, 0]})).unwrap();
    s.execute("layer.select", json!({"layers": [box_id.0]})).unwrap();
    h.run_steps(3);
    let keys = |h: &Harness<'_, EffectcraftApp>| -> Vec<[f64; 3]> {
        let l = h.state().session.active_comp().unwrap().layer(box_id).unwrap().clone();
        l.props.prop("transform/position").unwrap().keys.iter().map(|k| k.value.as_vec3()).collect()
    };
    let before = keys(&h);
    select_keys_of(&mut h, box_id, &["transform/position"]);
    let from = rect(&h, &format!("viewer.motionPath.{}.2", box_id.0)).center();
    let z = rect(&h, "viewer.comp").width() / 640.0;
    drag(&mut h, from, from + vec2(40.0, 120.0) * z);
    let after = keys(&h);
    // A comp offset (40, 120) is (120, -40) in the space of a parent turned by 90 degrees.
    for (i, (b, a)) in before.iter().zip(&after).enumerate() {
        assert!((a[0] - b[0] - 120.0).abs() < 2.0 && (a[1] - b[1] + 40.0).abs() < 2.0, "key {i} moved from {b:?} to {a:?}, not by (120, -40)");
    }
    assert!(h.state_mut().session.undo());
    assert_eq!(keys(&h), before, "one undo takes back the whole drag");
}

/// #4156: the same with Separate Dimensions on, where the dots stand for X and Y Position keys.
#[test]
fn dragging_a_selected_separated_motion_path_key_moves_all_selected_x_and_y_keys() {
    let (mut h, box_id) = box_with_motion_path([500.0, 100.0], 3.0);
    let s = &mut h.state_mut().session;
    s.execute("prop.separateDimensions", json!({"layer": box_id.0, "value": true})).unwrap();
    for (path, value) in [("transform/positionX", 300), ("transform/positionY", 250)] {
        s.execute("prop.addKey", json!({"layer": box_id.0, "path": path, "time": 1.0, "value": value})).unwrap();
    }
    h.run_steps(3);
    let axis = |h: &Harness<'_, EffectcraftApp>, path: &str| -> Vec<f64> {
        let l = h.state().session.active_comp().unwrap().layer(box_id).unwrap().clone();
        l.props.prop(path).unwrap().keys.iter().map(|k| k.value.as_f64()).collect()
    };
    let (x0, y0) = (axis(&h, "transform/positionX"), axis(&h, "transform/positionY"));
    assert_eq!((x0.len(), y0.len()), (3, 3));
    select_keys_of(&mut h, box_id, &["transform/positionX", "transform/positionY"]);
    let (from, to) = (screen(&h, [x0[2] as f32, y0[2] as f32]), screen(&h, [x0[2] as f32 + 40.0, y0[2] as f32 + 120.0]));
    drag(&mut h, from, to);
    for (name, before, d) in [("X", &x0, 40.0), ("Y", &y0, 120.0)] {
        let after = axis(&h, if name == "X" { "transform/positionX" } else { "transform/positionY" });
        for (i, (b, a)) in before.iter().zip(&after).enumerate() {
            assert!((a - b - d).abs() < 2.0, "{name} Position key {i} moved from {b} to {a}, not by {d}");
        }
    }
}

/// #4156: grabbing a dot of which only the X key is selected keeps the other selected X keys in the
/// selection: they follow, and the dot's Y key moves with its X key.
#[test]
fn dragging_a_partly_selected_separated_dot_keeps_the_selected_x_keys() {
    let (mut h, box_id) = box_with_motion_path([500.0, 100.0], 3.0);
    let s = &mut h.state_mut().session;
    s.execute("prop.separateDimensions", json!({"layer": box_id.0, "value": true})).unwrap();
    for (path, value) in [("transform/positionX", 300), ("transform/positionY", 250)] {
        s.execute("prop.addKey", json!({"layer": box_id.0, "path": path, "time": 1.0, "value": value})).unwrap();
    }
    h.run_steps(3);
    let axis = |h: &Harness<'_, EffectcraftApp>, path: &str| -> Vec<f64> {
        let l = h.state().session.active_comp().unwrap().layer(box_id).unwrap().clone();
        l.props.prop(path).unwrap().keys.iter().map(|k| k.value.as_f64()).collect()
    };
    let (x0, y0) = (axis(&h, "transform/positionX"), axis(&h, "transform/positionY"));
    select_keys_of(&mut h, box_id, &["transform/positionX"]);
    let (from, to) = (screen(&h, [x0[2] as f32, y0[2] as f32]), screen(&h, [x0[2] as f32 + 40.0, y0[2] as f32 + 120.0]));
    drag(&mut h, from, to);
    let (x1, y1) = (axis(&h, "transform/positionX"), axis(&h, "transform/positionY"));
    for (i, (b, a)) in x0.iter().zip(&x1).enumerate() {
        assert!((a - b - 40.0).abs() < 2.0, "X Position key {i} moved from {b} to {a}, not by 40");
    }
    assert!((y1[2] - y0[2] - 120.0).abs() < 2.0, "the dot's Y key moves with its X key: {} to {}", y0[2], y1[2]);
    assert_eq!(y1[..2], y0[..2], "the Y keys outside the dot were not selected");
}

/// #4156: a parent's and its child's Position keys selected together: the parent's move already
/// carries the child, so the child's own keys must not move on top of it.
#[test]
fn selected_child_keys_do_not_add_the_move_their_selected_parent_already_gives() {
    let (mut h, box_id) = box_with_motion_path([500.0, 100.0], 1.0);
    let plate = LayerId(layer_id(&h, "Plate"));
    let s = &mut h.state_mut().session;
    s.execute("prop.addKey", json!({"layer": plate.0, "path": "transform/position", "time": 0.0, "value": [320, 180, 0]})).unwrap();
    s.execute("prop.addKey", json!({"layer": plate.0, "path": "transform/position", "time": 2.0, "value": [320, 300, 0]})).unwrap();
    s.execute("layer.setParent", json!({"layers": [box_id.0], "parent": plate.0, "compensate": false})).unwrap();
    s.execute("layer.select", json!({"layers": [box_id.0, plate.0]})).unwrap();
    h.run_steps(3);
    let keys = |h: &Harness<'_, EffectcraftApp>, layer: LayerId| -> Vec<[f64; 3]> {
        let l = h.state().session.active_comp().unwrap().layer(layer).unwrap().clone();
        l.props.prop("transform/position").unwrap().keys.iter().map(|k| k.value.as_vec3()).collect()
    };
    let (plate_before, box_before) = (keys(&h, plate), keys(&h, box_id));
    select_keys_of_layers(&mut h, &[box_id, plate], &["transform/position"]);
    let from = rect(&h, &format!("viewer.motionPath.{}.1", plate.0)).center();
    let z = rect(&h, "viewer.comp").width() / 640.0;
    drag(&mut h, from, from + vec2(40.0, -60.0) * z);
    for (i, (b, a)) in plate_before.iter().zip(keys(&h, plate)).enumerate() {
        assert!((a[0] - b[0] - 40.0).abs() < 2.0 && (a[1] - b[1] + 60.0).abs() < 2.0, "parent key {i} moved from {b:?} to {a:?}, not by (40, -60)");
    }
    for (i, (b, a)) in box_before.iter().zip(keys(&h, box_id)).enumerate() {
        assert!((a[0] - b[0]).abs() < 2.0 && (a[1] - b[1]).abs() < 2.0, "child key {i} moved from {b:?} to {a:?}: the parent carries it");
    }
    // The same drag grabbing the child's dot: the parent's keys still move by the drag, the child's stay.
    assert!(h.state_mut().session.undo());
    assert_eq!((keys(&h, plate), keys(&h, box_id)), (plate_before.clone(), box_before.clone()), "one undo takes back the whole drag");
    h.run_steps(2);
    let from = rect(&h, &format!("viewer.motionPath.{}.0", box_id.0)).center();
    drag(&mut h, from, from + vec2(40.0, -60.0) * z);
    for (i, (b, a)) in plate_before.iter().zip(keys(&h, plate)).enumerate() {
        assert!(
            (a[0] - b[0] - 40.0).abs() < 2.0 && (a[1] - b[1] + 60.0).abs() < 2.0,
            "parent key {i} moved from {b:?} to {a:?}, not by (40, -60), child dot grabbed"
        );
    }
    for (i, (b, a)) in box_before.iter().zip(keys(&h, box_id)).enumerate() {
        assert!((a[0] - b[0]).abs() < 2.0 && (a[1] - b[1]).abs() < 2.0, "child key {i} moved from {b:?} to {a:?}, child dot grabbed");
    }
}

#[test]
fn dragging_selected_motion_keys_compensates_ancestors_at_each_key_time() {
    use effectcraft_engine::commands::expr_tools::eval_ctx;
    use effectcraft_engine::keyframe::Value;
    use effectcraft_engine::project::{Layer, Property};
    use effectcraft_engine::render::{EvalCtx, ExprHost};

    struct DrivenParent;
    impl ExprHost for DrivenParent {
        fn eval(&self, ctx: &EvalCtx<'_>, layer: &Layer, prop: &Property, value: &Value) -> Result<Value, String> {
            let [x, y, z] = value.as_vec3();
            let factor = if prop.match_id == "scale" {
                let position = ctx.position(layer, layer.transform().unwrap());
                1.0 + (position[0] - 400.0).max(0.0) / 80.0
            } else {
                2.0
            };
            Ok(Value::Vec3([x * factor, y, z]))
        }
    }

    let (mut h, child) = box_with_motion_path([430.0, 200.0], 1.5);
    let parent = LayerId(layer_id(&h, "Plate"));
    let s = &mut h.state_mut().session;
    s.expr = Some(std::sync::Arc::new(DrivenParent));
    let middle = s.execute("layer.newNull", json!({"name": "Middle"})).unwrap()["layer"].as_u64().unwrap();
    for path in ["transform/anchor", "transform/position"] {
        s.execute("prop.set", json!({"layer": middle, "path": path, "value": [0, 0, 0]})).unwrap();
    }
    s.execute("layer.setParent", json!({"layers": [middle], "parent": parent.0, "compensate": false})).unwrap();
    s.execute("layer.setParent", json!({"layers": [child.0], "parent": middle, "compensate": false})).unwrap();
    s.execute("layer.timing", json!({"layers": [child.0], "start": 0.5})).unwrap();
    let l = s.active_comp().unwrap().layer(child).unwrap();
    let child_times: Vec<_> = l.props.prop("transform/position").unwrap().keys.iter().map(|k| l.comp_time(k.time)).collect();
    for (time, x, angle) in [(child_times[0], 140, 0), (child_times[1], 200, 90)] {
        s.execute("prop.addKey", json!({"layer": parent.0, "path": "transform/position", "time": time.seconds(), "timeBase": "comp", "value": [x, 180, 0]}))
            .unwrap();
        s.execute("prop.addKey", json!({"layer": parent.0, "path": "transform/rotation", "time": time.seconds(), "timeBase": "comp", "value": angle})).unwrap();
    }
    s.execute("prop.setExpression", json!({"layer": parent.0, "path": "transform/position", "expression": "[value[0] * 2, value[1], value[2]]"})).unwrap();
    s.execute(
        "prop.setExpression",
        json!({"layer": parent.0, "path": "transform/scale", "expression": "[value[0] * (1 + Math.max(transform.position[0] - 400, 0) / 80), value[1], value[2]]"}),
    )
    .unwrap();
    s.execute("layer.select", json!({"layers": [child.0, parent.0]})).unwrap();
    let parent_position = s.active_comp().unwrap().layer(parent).unwrap().props.prop("transform/position").unwrap();
    let parent_key = json!({"layer": parent.0, "prop": parent_position.uid, "time": parent_position.keys[1].time.seconds()});
    select_keys_of(&mut h, child, &["transform/position"]);
    h.state_mut().session.execute("keys.select", json!({"keys": [parent_key], "add": true})).unwrap();
    h.run_steps(3);

    let world_positions = |h: &Harness<'_, EffectcraftApp>| {
        let s = &h.state().session;
        let (cid, comp) = (s.active_comp_id().unwrap(), s.active_comp().unwrap());
        let child = comp.layer(child).unwrap();
        child_times
            .iter()
            .map(|&time| {
                let ctx = eval_ctx(s, cid, comp, time);
                let anchor = ctx.v3(child, child.transform().unwrap(), "anchor", [0.0; 3]);
                ctx.world_matrix(child).apply(anchor.into())
            })
            .collect::<Vec<_>>()
    };
    let before = world_positions(&h);
    let z = rect(&h, "viewer.comp").width() / 640.0;
    for grabbed in [parent, child] {
        if grabbed == child {
            // The parent doesn't move at the playhead. The child's second key must still follow
            // the pointer because the drawn marker uses its own motion-path key time.
            h.state_mut().session.set_time(child_times[0]);
            h.run_steps(3);
        }
        let dot = format!("viewer.motionPath.{}.1", grabbed.0);
        let from = rect(&h, &dot).center();
        let to = from + vec2(40.0, -25.0) * z;
        drag(&mut h, from, to);
        if grabbed == child {
            assert!(rect(&h, &dot).center().distance(to) < 2.0, "the grabbed child marker must follow the pointer");
        }
        // The parent stays put at the first key. At the second it is rotated and moves and scales
        // through its expressions. Both child keys must travel by the same comp-space distance.
        for (start, end) in before.iter().zip(world_positions(&h)) {
            let d = end - *start;
            assert!((d.x - 40.0).abs() < 2.0 && (d.y + 25.0).abs() < 2.0, "child key moved by {d:?}, expected (40, -25)");
        }
        assert!(h.state_mut().session.undo());
        assert_eq!(world_positions(&h), before);
    }
}

#[test]
fn pen_tools_insert_a_key_at_the_editable_frame_dot_under_an_animated_parent() {
    use effectcraft_engine::commands::expr_tools::eval_ctx;
    use effectcraft_engine::time::Tick;

    let (mut h, child) = box_with_motion_path([500.0, 100.0], 1.0);
    let parent = layer_id(&h, "Plate");
    let s = &mut h.state_mut().session;
    s.execute("layer.setParent", json!({"layers": [child.0], "parent": parent, "compensate": false})).unwrap();
    for (time, angle) in [(0.0, 0), (1.0, 180), (2.0, 0)] {
        s.execute("prop.addKey", json!({"layer": parent, "path": "transform/rotation", "time": time, "value": angle})).unwrap();
    }
    let comp = s.active_comp().unwrap();
    let time = comp.frame_rate.snap_nearest(Tick::from_seconds_f64(1.0));
    let ectx = eval_ctx(s, s.active_comp_id().unwrap(), comp, time);
    let layer = comp.layer(child).unwrap();
    let anchor = ectx.v3(layer, layer.transform().unwrap(), "anchor", [0.0; 3]);
    let world = ectx.world_matrix(layer).apply(anchor.into());
    // Both child keys have the same parent rotation. The exact midpoint is on the other side
    // of the parent's anchor from where interpolation between the endpoint transforms puts it.
    h.run_steps(3);
    let at = screen(&h, [world.x as f32, world.y as f32]);
    for tool in [Tool::Pen, Tool::PenAdd] {
        h.state_mut().ui.tool = tool;
        h.run_steps(2);
        click(&mut h, at);
        let keys = &h.state().session.active_comp().unwrap().layer(child).unwrap().props.prop("transform/position").unwrap().keys;
        assert_eq!(keys.len(), 3, "{tool:?} should insert a motion-path key");
        assert_eq!(keys[1].time, time, "{tool:?} should insert at the chosen frame");
        // Add Vertex commits on release, after that frame's overlays were gathered. The previous
        // frame can still report the old second key under the same index.
        let id = format!("viewer.motionPath.{}.1", child.0);
        let marker = h.state().auto.elements.iter().find(|e| e.id == id).unwrap_or_else(|| panic!("{tool:?} did not draw the new key"));
        let [x, y, width, height] = marker.rect;
        let center = pos2(x + width * 0.5, y + height * 0.5);
        assert!(center.distance(at) < 1.0, "{tool:?} moved the new key from {at:?} to {center:?}");
        assert!(h.state_mut().session.undo());
    }
}

/// #4156: roving keys change their times when the keys around them move. The selected keys still
/// all move by the drag offset, not the key that sits at an old time.
#[test]
fn dragging_selected_motion_path_keys_with_roving_keys_between_moves_every_key() {
    let (mut h, box_id) = box_with_motion_path([500.0, 100.0], 1.0);
    let s = &mut h.state_mut().session;
    s.execute("prop.addKey", json!({"layer": box_id.0, "path": "transform/position", "time": 1.0, "value": [150, 100, 0]})).unwrap();
    s.execute("prop.addKey", json!({"layer": box_id.0, "path": "transform/position", "time": 3.0, "value": [600, 100, 0]})).unwrap();
    let uid = s.active_comp().unwrap().layer(box_id).unwrap().props.prop("transform/position").unwrap().uid;
    let entries: Vec<_> = [1.0, 2.0].iter().map(|t| json!({"layer": box_id.0, "prop": uid, "time": t})).collect();
    s.execute("keys.select", json!({"keys": entries})).unwrap();
    s.execute("keys.interpolation", json!({"roving": true})).unwrap();
    h.run_steps(3);
    let keys = |h: &Harness<'_, EffectcraftApp>| -> Vec<(f64, [f64; 3])> {
        let l = h.state().session.active_comp().unwrap().layer(box_id).unwrap().clone();
        l.props.prop("transform/position").unwrap().keys.iter().map(|k| (k.time.seconds(), k.value.as_vec3())).collect()
    };
    let before = keys(&h);
    assert!((before[1].0 - 1.0).abs() > 0.1, "the roving key was retimed along the path: {before:?}");
    select_keys_of(&mut h, box_id, &["transform/position"]);
    // One big pointer step: the key that sits at an old time after the first write is a neighbour.
    let (from, to) = (screen(&h, [100.0, 100.0]), screen(&h, [100.0, 350.0]));
    h.input_mut().events.push(Event::PointerMoved(from));
    h.input_mut().events.push(Event::PointerButton { pos: from, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() });
    h.step();
    h.input_mut().events.push(Event::PointerMoved(to));
    h.step();
    h.input_mut().events.push(Event::PointerButton { pos: to, button: egui::PointerButton::Primary, pressed: false, modifiers: Default::default() });
    h.run_steps(2);
    let after = keys(&h);
    assert_eq!(after.len(), 4);
    for (i, (b, a)) in before.iter().zip(&after).enumerate() {
        assert!((a.1[0] - b.1[0]).abs() < 2.0 && (a.1[1] - b.1[1] - 250.0).abs() < 2.0, "key {i} moved from {:?} to {:?}, not by (0, 250)", b.1, a.1);
    }
}

/// #4156: the layers a key drag takes along are no snap targets: a layer edge next to the grabbed
/// key does not pull the key back and forth while the edge itself moves with the drag.
#[test]
fn dragged_along_layers_are_not_snap_targets_of_a_motion_path_key_drag() {
    let (mut h, box_id) = box_with_motion_path([500.0, 100.0], 1.0);
    // A 100×100 layer whose left edge, x 102, is 4 px from where the grabbed key is dragged to.
    let target = h.state_mut().session.execute("layer.newSolid", json!({"name": "Target", "color": "#20e040", "width": 100, "height": 100})).unwrap()["layer"]
        .as_u64()
        .unwrap();
    let s = &mut h.state_mut().session;
    for t in [0.0, 2.0] {
        s.execute("prop.addKey", json!({"layer": target, "path": "transform/position", "time": t, "value": [152, 100, 0]})).unwrap();
    }
    s.execute("view.snapping", json!({"value": true})).unwrap();
    s.execute("layer.select", json!({"layers": [box_id.0]})).unwrap();
    h.run_steps(3);
    select_keys_of_layers(&mut h, &[box_id, LayerId(target)], &["transform/position"]);
    let (from, to) = (screen(&h, [100.0, 100.0]), screen(&h, [106.0, 100.0]));
    hold_drag(&mut h, from, to, Default::default());
    let l = h.state().session.active_comp().unwrap().layer(box_id).unwrap().clone();
    let key = l.props.prop("transform/position").unwrap().keys[0].value.as_vec3();
    assert!((key[0] - 106.0).abs() < 0.5 && (key[1] - 100.0).abs() < 0.5, "the key lands where the pointer is: {key:?}");
}

/// The first mask path of layer `name`.
fn mask_path(h: &Harness<'_, EffectcraftApp>, name: &str) -> effectcraft_engine::keyframe::ShapePath {
    let l = h.state().session.active_comp().unwrap().layers.iter().find(|l| l.name == name).unwrap().clone();
    l.masks().unwrap().groups().next().unwrap().get("path").unwrap().value.as_path().unwrap().clone()
}

/// #1544: a Shift-click with the Pen puts the next point straight below, beside or diagonal to the
/// one before it; without Shift it goes where it was clicked.
#[test]
fn pen_shift_click_draws_a_straight_segment() {
    let mut h = harness();
    let plate = layer_id(&h, "Plate");
    h.state_mut().session.execute("layer.select", json!({"layers": [plate]})).unwrap();
    h.state_mut().session.execute("view.snapping", json!({"value": false})).unwrap();
    h.state_mut().ui.tool = Tool::Pen;
    h.run_steps(2);
    let first = screen(&h, [100.0, 60.0]);
    click(&mut h, first);
    let shift_click = |h: &mut Harness<'_, EffectcraftApp>, p: Pos2| {
        let shift = egui::Modifiers::SHIFT;
        h.input_mut().events.push(Event::ModifiersChanged(shift));
        h.input_mut().events.push(Event::PointerMoved(p));
        h.step();
        h.input_mut().events.push(Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed: true, modifiers: shift });
        h.step();
        h.input_mut().events.push(Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed: false, modifiers: shift });
        h.input_mut().events.push(Event::ModifiersChanged(egui::Modifiers::NONE));
        h.run_steps(2);
    };
    let down = screen(&h, [112.0, 250.0]);
    shift_click(&mut h, down);
    let free = screen(&h, [300.0, 290.0]);
    click(&mut h, free);
    let drawn = mask_path(&h, "Plate");
    let near = |a: [f64; 2], b: [f64; 2]| (a[0] - b[0]).abs() < 1.0 && (a[1] - b[1]).abs() < 1.0;
    assert_eq!(drawn.vertices.len(), 3, "{drawn:?}");
    assert!(near(drawn.vertices[1], [100.0, 250.0]), "straight down: {drawn:?}");
    assert!(near(drawn.vertices[2], [300.0, 290.0]), "no Shift, no constraint: {drawn:?}");
}

/// Drawing a mask with the Pen, moving a point and undoing take one action back per undo; a
/// double-click on a point selects all of them in a free-transform box, and dragging inside it
/// (or, once the box is gone, dragging a point) moves the whole mask (#290).
#[test]
fn pen_mask_undoes_step_by_step_and_double_click_moves_the_whole_mask() {
    let mut h = harness();
    let plate = layer_id(&h, "Plate");
    h.state_mut().session.execute("layer.select", json!({"layers": [plate]})).unwrap();
    h.state_mut().session.execute("view.snapping", json!({"value": false})).unwrap();
    h.state_mut().ui.tool = Tool::Pen;
    h.run_steps(2);
    let corners = [[100.0, 60.0], [500.0, 60.0], [500.0, 300.0], [100.0, 300.0]];
    for p in corners.iter().chain([&corners[0]]) {
        let at = screen(&h, [p[0] as f32, p[1] as f32]);
        click(&mut h, at);
    }
    let drawn = mask_path(&h, "Plate");
    let near = |a: [f64; 2], b: [f64; 2]| (a[0] - b[0]).abs() < 1.0 && (a[1] - b[1]).abs() < 1.0;
    assert!(drawn.closed && drawn.vertices.len() == 4 && drawn.vertices.iter().zip(&corners).all(|(v, c)| near(*v, *c)), "{drawn:?}");
    h.state_mut().ui.tool = Tool::Selection;
    h.run_steps(2);
    // Move one point: one undo step puts it back, the next reopens the path, the next removes the
    // last point.
    let (from, to) = (screen(&h, [500.0, 60.0]), screen(&h, [520.0, 80.0]));
    drag(&mut h, from, to);
    let moved = mask_path(&h, "Plate");
    assert!(near(moved.vertices[1], [520.0, 80.0]) && moved.vertices[0] == drawn.vertices[0], "{moved:?}");
    let undo = |h: &mut Harness<'_, EffectcraftApp>| {
        h.state_mut().session.execute("edit.undo", json!({})).unwrap();
        h.run_steps(2);
        mask_path(h, "Plate")
    };
    assert_eq!(undo(&mut h), drawn);
    assert!(!undo(&mut h).closed);
    assert_eq!(undo(&mut h).vertices.len(), 3);
    for _ in 0..3 {
        h.state_mut().session.execute("edit.redo", json!({})).unwrap();
    }
    h.run_steps(2);
    // Double-click a point: all of them selected, in a free-transform box.
    let at = screen(&h, [100.0, 300.0]);
    h.input_mut().events.push(Event::PointerMoved(at));
    h.step();
    // One press per step, as the runtime takes them.
    for pressed in [true, false, true, false] {
        h.input_mut().events.push(Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() });
        if pressed {
            h.step();
        }
    }
    h.run_steps(3);
    assert_eq!(h.state().session.state.selected_vertices.len(), 4);
    assert!(h.state().auto.find("viewer.freeTransform.handle.0").is_some(), "the free-transform box is up");
    // Dragging inside the box moves the whole mask.
    let (from, to) = (screen(&h, [300.0, 120.0]), screen(&h, [310.0, 130.0]));
    drag(&mut h, from, to);
    let path = mask_path(&h, "Plate");
    assert!(path.vertices.iter().zip(&moved.vertices).all(|(v, c)| near(*v, [c[0] + 10.0, c[1] + 10.0])), "{path:?}");
    // A click away ends the box; the points stay selected and dragging one moves them all.
    let away = screen(&h, [600.0, 340.0]);
    click(&mut h, away);
    h.run_steps(2);
    assert!(h.state().auto.find("viewer.freeTransform.handle.0").is_none());
    let (from, to) = (screen(&h, [110.0, 310.0]), screen(&h, [100.0, 300.0]));
    drag(&mut h, from, to);
    let back = mask_path(&h, "Plate");
    assert!(back.vertices.iter().zip(&moved.vertices).all(|(v, c)| near(*v, *c)), "{back:?}");
}

/// #513: clicking away from a mask's path, even on its own layer, deselects the mask's points;
/// the layer stays selected.
#[test]
fn clicking_off_a_mask_deselects_its_points() {
    let mut h = harness();
    let plate = layer_id(&h, "Plate");
    let s = &mut h.state_mut().session;
    s.execute("layer.select", json!({"layers": [plate]})).unwrap();
    s.execute("mask.new", json!({"layer": plate, "vertices": [[100.0, 60.0], [500.0, 60.0], [500.0, 300.0], [100.0, 300.0]], "closed": true})).unwrap();
    h.state_mut().ui.tool = Tool::Selection;
    h.run_steps(2);
    let at = screen(&h, [500.0, 60.0]);
    click(&mut h, at);
    assert_eq!(h.state().session.state.selected_vertices.len(), 1, "a click on a point selects it");
    let away = screen(&h, [200.0, 250.0]);
    click(&mut h, away);
    assert!(h.state().session.state.selected_vertices.is_empty(), "a click off the path deselects its points");
    assert_eq!(h.state().session.state.selected_layers, vec![LayerId(plate)], "the layer stays selected");
}

fn pen_target(kind: &str, side: f64) -> (Harness<'static, EffectcraftApp>, u64, u64) {
    let mut h = harness();
    let corners = [[100.0, 60.0], [100.0 + side, 60.0], [100.0 + side, 60.0 + side.min(240.0)], [100.0, 60.0 + side.min(240.0)]];
    let s = &mut h.state_mut().session;
    s.execute("view.snapping", json!({"value": false})).unwrap();
    let (layer, uid) = if kind == "mask" {
        let plate = s.active_comp().unwrap().layers.iter().find(|l| l.name == "Plate").unwrap().id.0;
        let m = s.execute("mask.new", json!({"layer": plate, "vertices": corners, "closed": true})).unwrap()["mask"].as_u64().unwrap();
        (plate, m)
    } else {
        let r = s
            .execute("shape.newPath", json!({"vertices": corners, "closed": true, "space": "comp", "fill": false, "stroke": "#ffffff", "strokeWidth": 2}))
            .unwrap();
        (r["layer"].as_u64().unwrap(), r["path"].as_u64().unwrap())
    };
    s.execute("layer.select", json!({"layers": [layer]})).unwrap();
    s.state.selected_vertices.clear();
    h.state_mut().ui.tool = Tool::Pen;
    h.run_steps(3);
    (h, layer, uid)
}

fn path_by_uid(h: &Harness<'_, EffectcraftApp>, layer: u64, uid: u64) -> effectcraft_engine::keyframe::ShapePath {
    let l = h.state().session.active_comp().unwrap().layer(LayerId(layer)).unwrap().clone();
    l.props.find_group(uid).unwrap().get("path").unwrap().value.as_path().unwrap().clone()
}

fn drawn_paths(h: &Harness<'_, EffectcraftApp>) -> usize {
    let comp = h.state().session.active_comp().unwrap();
    let shape_paths = |l: &effectcraft_engine::project::Layer| {
        let mut n = 0;
        let mut stack: Vec<&effectcraft_engine::project::PropGroup> = l.props.sub("contents").into_iter().collect();
        while let Some(g) = stack.pop() {
            n += usize::from(g.get("path").is_some());
            stack.extend(g.groups());
            stack.extend(g.sub("contents"));
        }
        n
    };
    comp.layers.len() + comp.layers.iter().map(|l| l.masks().map_or(0, |m| m.groups().count()) + shape_paths(l)).sum::<usize>()
}

fn click_with(h: &mut Harness<'_, EffectcraftApp>, p: Pos2, modifiers: egui::Modifiers) {
    h.input_mut().events.push(Event::ModifiersChanged(modifiers));
    h.input_mut().events.push(Event::PointerMoved(p));
    h.step();
    h.input_mut().events.push(Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed: true, modifiers });
    h.step();
    h.input_mut().events.push(Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed: false, modifiers });
    h.input_mut().events.push(Event::ModifiersChanged(egui::Modifiers::NONE));
    h.run_steps(2);
}

fn cursor_at(h: &mut Harness<'_, EffectcraftApp>, p: Pos2, modifiers: egui::Modifiers) -> egui::CursorIcon {
    h.input_mut().events.push(Event::ModifiersChanged(modifiers));
    h.input_mut().events.push(Event::PointerMoved(p));
    h.run_steps(2);
    h.output().platform_output.cursor_icon
}

#[test]
fn pen_drags_an_existing_point_instead_of_adding_one() {
    for side in [400.0, 30.0] {
        for kind in ["mask", "shapePath"] {
            let (mut h, layer, uid) = pen_target(kind, side);
            let before = path_by_uid(&h, layer, uid);
            let paths = drawn_paths(&h);
            let undo = h.state().session.history.undo.len();
            let from = rect(&h, &format!("viewer.{kind}.{uid}.vertex.1")).center();
            drag(&mut h, from, from + vec2(40.0, 20.0));
            let after = path_by_uid(&h, layer, uid);
            assert_eq!(after.vertices.len(), before.vertices.len(), "{kind}, side {side}: no point added: {after:?}");
            assert_eq!(drawn_paths(&h), paths, "{kind}, side {side}: no new path");
            assert!(
                after.vertices[1][0] > before.vertices[1][0] && after.vertices[1][1] > before.vertices[1][1],
                "{kind}, side {side}: the point follows: {after:?}"
            );
            assert_eq!((after.vertices[0], &after.vertices[2..]), (before.vertices[0], &before.vertices[2..]), "{kind}, side {side}: only that point moves");
            assert_eq!(h.state().session.history.undo.len(), undo + 1, "{kind}, side {side}: one undo step");
        }
    }
}

#[test]
fn pen_alt_click_converts_and_ctrl_click_deletes_a_point() {
    for kind in ["mask", "shapePath"] {
        let (mut h, layer, uid) = pen_target(kind, 300.0);
        let before = path_by_uid(&h, layer, uid);
        let paths = drawn_paths(&h);
        let undo = h.state().session.history.undo.len();
        let at = rect(&h, &format!("viewer.{kind}.{uid}.vertex.2")).center();
        click_with(&mut h, at, egui::Modifiers::ALT);
        let smooth = path_by_uid(&h, layer, uid);
        assert_eq!(smooth.vertices, before.vertices, "{kind}: no point added or moved");
        assert_ne!(smooth.out_tangents[2], [0.0; 2], "{kind}: Alt-click makes the corner smooth");
        assert_eq!(h.state().session.history.undo.len(), undo + 1, "{kind}: one undo step");
        click_with(&mut h, at, egui::Modifiers::ALT);
        assert_eq!(path_by_uid(&h, layer, uid).out_tangents[2], [0.0; 2], "{kind}: and a corner again");
        h.state_mut().session.state.selected_vertices.clear();
        h.run_steps(2);
        click_with(&mut h, at, egui::Modifiers::COMMAND);
        let deleted = path_by_uid(&h, layer, uid);
        assert_eq!(deleted.vertices.len(), 3, "{kind}: Ctrl/Cmd-click deletes the point");
        assert!(!deleted.vertices.contains(&before.vertices[2]), "{kind}: the point under the pen: {deleted:?}");
        assert_eq!(drawn_paths(&h), paths, "{kind}: no new path");
        assert_eq!(h.state().session.history.undo.len(), undo + 3, "{kind}: one undo step each");
        h.state_mut().session.undo();
        assert_eq!(path_by_uid(&h, layer, uid).vertices, before.vertices, "{kind}: undo puts the point back");
    }
}

#[test]
fn pen_drags_a_tangent_handle_of_the_selected_point() {
    for kind in ["mask", "shapePath"] {
        let (mut h, layer, uid) = pen_target(kind, 300.0);
        let s = &mut h.state_mut().session;
        s.execute("mask.setVertex", json!({"layer": layer, "mask": uid, "index": 0, "out": [40, 0], "in": [-40, 0]})).unwrap();
        s.execute("mask.selectVertices", json!({"vertices": [{"layer": layer, "mask": uid, "index": 0}]})).unwrap();
        h.run_steps(2);
        let z = rect(&h, "viewer.comp").width() / 640.0;
        let handle = rect(&h, &format!("viewer.{kind}.{uid}.vertex.0")).center() + vec2(40.0 * z, 0.0);
        assert_eq!(cursor_at(&mut h, handle, egui::Modifiers::NONE), egui::CursorIcon::Move, "{kind}: a handle moves");
        let before = path_by_uid(&h, layer, uid);
        drag(&mut h, handle, handle + vec2(0.0, 30.0));
        let pulled = path_by_uid(&h, layer, uid);
        let near = |a: [f64; 2], b: [f64; 2]| (a[0] - b[0]).abs() < 1e-6 && (a[1] - b[1]).abs() < 1e-6;
        assert_eq!(pulled.vertices, before.vertices, "{kind}: no point added or moved");
        assert!(pulled.out_tangents[0][1] > 0.0, "{kind}: the handle follows: {pulled:?}");
        assert!(near(pulled.in_tangents[0], [-pulled.out_tangents[0][0], -pulled.out_tangents[0][1]]), "{kind}: the other side mirrors it");
        let handle = handle + vec2(0.0, 30.0);
        drag_path(&mut h, &[handle, handle + vec2(0.0, 30.0)], egui::Modifiers::ALT);
        let split = path_by_uid(&h, layer, uid);
        assert!(split.out_tangents[0][1] > pulled.out_tangents[0][1], "{kind}: the handle follows: {split:?}");
        assert_eq!(split.in_tangents[0], pulled.in_tangents[0], "{kind}: Alt moves one side only");
    }
}

#[test]
fn pen_pointer_shows_what_a_press_does() {
    let (mut h, layer, uid) = pen_target("mask", 300.0);
    let point = rect(&h, &format!("viewer.mask.{uid}.vertex.1")).center();
    assert_eq!(cursor_at(&mut h, point, egui::Modifiers::NONE), egui::CursorIcon::Move, "a point moves");
    assert_eq!(cursor_at(&mut h, point, egui::Modifiers::SHIFT), egui::CursorIcon::Move, "Shift: a point moves on one axis");
    assert_eq!(cursor_at(&mut h, point, egui::Modifiers::ALT), egui::CursorIcon::None, "Alt: the Convert pen is painted");
    assert_eq!(cursor_at(&mut h, point, egui::Modifiers::COMMAND), egui::CursorIcon::None, "Ctrl/Cmd: the Delete pen is painted");
    let empty = screen(&h, [250.0, 200.0]);
    assert_eq!(cursor_at(&mut h, empty, egui::Modifiers::NONE), egui::CursorIcon::None);
    click(&mut h, empty);
    let masks = |h: &Harness<'_, EffectcraftApp>| {
        let l = h.state().session.active_comp().unwrap().layer(LayerId(layer)).unwrap().clone();
        l.masks().unwrap().groups().map(|g| (g.uid, g.get("path").unwrap().value.as_path().unwrap().vertices.len())).collect::<Vec<_>>()
    };
    let drawing = masks(&h).into_iter().find(|m| m.0 != uid).expect("a new mask").0;
    assert_eq!(cursor_at(&mut h, point, egui::Modifiers::NONE), egui::CursorIcon::None, "while drawing, the pen draws on a point");
    click(&mut h, point);
    let edge = screen(&h, [250.0, 60.0]);
    assert_eq!(cursor_at(&mut h, edge, egui::Modifiers::NONE), egui::CursorIcon::None, "and on a segment");
    click(&mut h, edge);
    assert_eq!(masks(&h), vec![(uid, 4), (drawing, 3)], "both presses added to the path being drawn");
}

#[test]
fn pen_edits_motion_path_keys() {
    let (mut h, box_id) = box_with_motion_path([500.0, 100.0], 1.0);
    h.state_mut().ui.tool = Tool::Pen;
    h.run_steps(3);
    let paths = drawn_paths(&h);
    let keys = |h: &Harness<'_, EffectcraftApp>| {
        h.state().session.active_comp().unwrap().layer(box_id).unwrap().props.prop("transform/position").unwrap().keys.clone()
    };
    let key = screen(&h, [500.0, 100.0]);
    assert_eq!(cursor_at(&mut h, key, egui::Modifiers::NONE), egui::CursorIcon::Move, "a key moves");
    let undo = h.state().session.history.undo.len();
    let to = screen(&h, [500.0, 300.0]);
    drag(&mut h, key, to);
    let v1 = keys(&h)[1].value.as_vec3();
    assert!((v1[1] - 300.0).abs() < 2.0 && (v1[0] - 500.0).abs() < 2.0, "the key follows the pen: {v1:?}");
    assert_eq!(drawn_paths(&h), paths, "no mask or path is drawn");
    assert_eq!(h.state().session.history.undo.len(), undo + 1, "one undo step");
    click_with(&mut h, to, egui::Modifiers::ALT);
    let k = keys(&h);
    assert!(!k[1].spatial_auto && k[1].spatial_in == [0.0; 3] && k[1].spatial_out == [0.0; 3], "Alt-click makes the key Linear");
    click_with(&mut h, to, egui::Modifiers::COMMAND);
    assert_eq!(keys(&h).len(), 1, "Ctrl/Cmd-click deletes the key");
    assert_eq!(drawn_paths(&h), paths, "no mask or path is drawn");
}

fn drawn_mask(h: &Harness<'_, EffectcraftApp>, layer: u64, existing: u64) -> (u64, effectcraft_engine::keyframe::ShapePath) {
    let l = h.state().session.active_comp().unwrap().layer(LayerId(layer)).unwrap().clone();
    let g = l.masks().unwrap().groups().find(|g| g.uid != existing).expect("a drawn mask").clone();
    (g.uid, g.get("path").unwrap().value.as_path().unwrap().clone())
}

#[test]
fn pen_alt_and_ctrl_on_the_first_point_edit_it_while_drawing() {
    let (mut h, layer, uid) = pen_target("mask", 30.0);
    let [p0, p1, p2] = [[200.0, 150.0], [300.0, 150.0], [300.0, 250.0]].map(|p| screen(&h, p));
    for p in [p0, p1, p2] {
        click(&mut h, p);
    }
    click_with(&mut h, p0, egui::Modifiers::ALT);
    let (_, path) = drawn_mask(&h, layer, uid);
    assert!(!path.closed && path.vertices.len() == 3, "Alt converts the first point instead of closing: {path:?}");
    assert!(path.out_tangents[0] != [0.0; 2], "the first point is smooth: {path:?}");
    click_with(&mut h, p0, egui::Modifiers::COMMAND);
    let (_, path) = drawn_mask(&h, layer, uid);
    assert!(!path.closed && path.vertices.len() == 2, "Ctrl/Cmd deletes the first point instead of closing: {path:?}");
    click(&mut h, p1);
    assert!(drawn_mask(&h, layer, uid).1.closed, "a plain click on the first point still closes");
}

#[test]
fn pen_resumes_an_open_path_from_7_points_beyond_its_end() {
    let (mut h, layer, uid) = pen_target("mask", 30.0);
    let [p0, p1, p2] = [[200.0, 150.0], [300.0, 150.0], [300.0, 250.0]].map(|p| screen(&h, p));
    click(&mut h, p0);
    click(&mut h, p1);
    h.state_mut().ui.tool = Tool::Selection;
    h.run_steps(2);
    h.state_mut().ui.tool = Tool::Pen;
    h.run_steps(2);
    let near = p1 + egui::vec2(7.0, 0.0);
    assert_eq!(cursor_at(&mut h, near, egui::Modifiers::NONE), egui::CursorIcon::Move, "the end point is under the pen");
    click(&mut h, near);
    click(&mut h, p2);
    let (_, path) = drawn_mask(&h, layer, uid);
    assert_eq!(path.vertices.len(), 3, "the click resumed the path and the next one added to it: {path:?}");
    assert_eq!(h.state().session.active_comp().unwrap().layer(LayerId(layer)).unwrap().masks().unwrap().groups().count(), 2, "no new mask");
}

#[test]
fn pen_resumes_the_topmost_of_two_open_paths_that_end_together() {
    for offset in [3.0, 7.0] {
        let (mut h, layer, uid) = pen_target("mask", 30.0);
        let s = &mut h.state_mut().session;
        let mut open = |vertices: serde_json::Value| {
            s.execute("mask.new", json!({"layer": layer, "vertices": vertices, "closed": false})).unwrap()["mask"].as_u64().unwrap()
        };
        let below = open(json!([[200, 150], [300, 150]]));
        let top = open(json!([[300, 250], [300, 150]]));
        h.run_steps(3);
        let count = |h: &Harness<'_, EffectcraftApp>, m: u64| path_by_uid(h, layer, m).vertices.len();
        let (end, next) = (screen(&h, [300.0, 150.0]) + egui::vec2(offset, 0.0), screen(&h, [380.0, 200.0]));
        click(&mut h, end);
        click(&mut h, next);
        assert_eq!((count(&h, top), count(&h, below)), (3, 2), "{offset} pt away: the click resumes the path drawn on top");
        assert_eq!(count(&h, uid), 4);
    }
}

#[test]
fn pen_ctrl_click_does_nothing_when_the_point_changed_before_release() {
    let (mut h, layer, uid) = pen_target("mask", 300.0);
    let pressed = rect(&h, &format!("viewer.mask.{uid}.vertex.2")).center();
    let m = egui::Modifiers::COMMAND;
    h.input_mut().events.push(Event::ModifiersChanged(m));
    h.input_mut().events.push(Event::PointerMoved(pressed));
    h.step();
    h.input_mut().events.push(Event::PointerButton { pos: pressed, button: egui::PointerButton::Primary, pressed: true, modifiers: m });
    h.step();
    h.state_mut().session.execute("mask.deleteVertices", json!({"vertices": [{"layer": layer, "mask": uid, "index": 1}]})).unwrap();
    h.step();
    let after_script = path_by_uid(&h, layer, uid);
    h.input_mut().events.push(Event::PointerButton { pos: pressed, button: egui::PointerButton::Primary, pressed: false, modifiers: m });
    h.input_mut().events.push(Event::ModifiersChanged(egui::Modifiers::NONE));
    h.run_steps(2);
    assert_eq!(path_by_uid(&h, layer, uid), after_script, "the press named a point that has moved in the list: nothing more is deleted");
}

fn pen_gesture_with_an_edit(
    h: &mut Harness<'_, EffectcraftApp>,
    from: Pos2,
    to: Pos2,
    modifiers: egui::Modifiers,
    at_move: usize,
    edit: impl FnOnce(&mut Session),
) {
    let mut edit = Some(edit);
    h.input_mut().events.push(Event::ModifiersChanged(modifiers));
    h.input_mut().events.push(Event::PointerMoved(from));
    h.step();
    h.input_mut().events.push(Event::PointerButton { pos: from, button: egui::PointerButton::Primary, pressed: true, modifiers });
    h.step();
    let moves = if from == to { 0 } else { 8 };
    for i in 0..=moves {
        if i == at_move
            && let Some(edit) = edit.take()
        {
            edit(&mut h.state_mut().session);
            h.step();
        }
        if i < moves {
            h.input_mut().events.push(Event::PointerMoved(from + (to - from) * ((i + 1) as f32 / moves as f32)));
            h.step();
        }
    }
    h.input_mut().events.push(Event::PointerButton { pos: to, button: egui::PointerButton::Primary, pressed: false, modifiers });
    h.input_mut().events.push(Event::ModifiersChanged(egui::Modifiers::NONE));
    h.run_steps(2);
}

fn position_keys(h: &Harness<'_, EffectcraftApp>, layer: LayerId, path: &str) -> Vec<(f64, [f64; 3])> {
    let l = h.state().session.active_comp().unwrap().layer(layer).unwrap().clone();
    l.props.prop(path).unwrap().keys.iter().map(|k| (k.time.seconds(), k.value.as_vec3())).collect()
}

fn delete_key(s: &mut Session, layer: LayerId, path: &str, time: f64) {
    let prop = s.active_comp().unwrap().layer(layer).unwrap().props.prop(path).unwrap().uid;
    s.execute("keys.select", json!({"keys": [{"layer": layer.0, "prop": prop, "time": time}]})).unwrap();
    s.execute("keys.delete", json!({})).unwrap();
}

#[test]
fn pen_ctrl_click_on_a_separated_dot_does_nothing_when_an_axis_key_went_before_release() {
    let (mut h, box_id) = box_with_motion_path([500.0, 300.0], 1.0);
    let s = &mut h.state_mut().session;
    s.execute("prop.separateDimensions", json!({"layer": box_id.0, "value": true})).unwrap();
    for time in [1.5, 3.0] {
        s.execute("prop.addKey", json!({"layer": box_id.0, "path": "transform/positionX", "time": time, "value": 500})).unwrap();
    }
    h.state_mut().ui.tool = Tool::Pen;
    h.run_steps(3);
    let dot = screen(&h, [500.0, 300.0]);
    let mut after_script = None;
    pen_gesture_with_an_edit(&mut h, dot, dot, egui::Modifiers::COMMAND, 0, |s| {
        delete_key(s, box_id, "transform/positionX", 2.0);
        after_script = Some(s.project.clone());
    });
    let count = |path: &str| position_keys(&h, box_id, path).len();
    assert_eq!((count("transform/positionX"), count("transform/positionY")), (3, 2), "no other X key is deleted in its place, nor the Y key");
    assert!(std::sync::Arc::ptr_eq(&h.state().session.project, &after_script.unwrap()), "the click changes nothing");
}

#[test]
fn pen_ctrl_click_does_nothing_when_another_point_took_the_pressed_ones_place() {
    let (mut h, layer, _) = pen_target("mask", 300.0);
    let uid = h
        .state_mut()
        .session
        .execute("mask.new", json!({"layer": layer, "vertices": [[150, 320], [250, 320], [252, 320], [252, 340]], "closed": false}))
        .unwrap()["mask"]
        .as_u64()
        .unwrap();
    h.run_steps(3);
    let pressed = screen(&h, [250.0, 320.0]);
    pen_gesture_with_an_edit(&mut h, pressed, pressed, egui::Modifiers::COMMAND, 0, |s| {
        s.execute("mask.deleteVertices", json!({"vertices": [{"layer": layer, "mask": uid, "index": 1}]})).unwrap();
    });
    assert_eq!(path_by_uid(&h, layer, uid).vertices, vec![[150.0, 320.0], [252.0, 320.0], [252.0, 340.0]], "the point that slid into its place stays");
}

#[test]
fn pen_alt_drag_pulls_no_tangents_when_the_path_changed_before_the_drag() {
    let (mut h, layer, uid) = pen_target("mask", 300.0);
    let from = rect(&h, &format!("viewer.mask.{uid}.vertex.2")).center();
    let mut after_script = None;
    pen_gesture_with_an_edit(&mut h, from, from + vec2(0.0, 60.0), egui::Modifiers::ALT, 0, |s| {
        s.execute("mask.deleteVertices", json!({"vertices": [{"layer": layer, "mask": uid, "index": 1}]})).unwrap();
        after_script = Some(path_by_uid_in(s, layer, uid));
    });
    assert_eq!(path_by_uid(&h, layer, uid), after_script.unwrap(), "no tangents land on the point now at that index");
}

fn path_by_uid_in(s: &Session, layer: u64, uid: u64) -> effectcraft_engine::keyframe::ShapePath {
    let l = s.active_comp().unwrap().layer(LayerId(layer)).unwrap();
    l.props.find_group(uid).unwrap().get("path").unwrap().value.as_path().unwrap().clone()
}

#[test]
fn pen_point_drag_stops_when_the_selection_changes_under_it() {
    let (mut h, layer, uid) = pen_target("mask", 300.0);
    let before = path_by_uid(&h, layer, uid);
    let from = rect(&h, &format!("viewer.mask.{uid}.vertex.1")).center();
    pen_gesture_with_an_edit(&mut h, from, from + vec2(40.0, 40.0), egui::Modifiers::NONE, 4, |s| {
        s.execute("mask.selectVertices", json!({"vertices": [{"layer": layer, "mask": uid, "index": 3}]})).unwrap();
    });
    let after = path_by_uid(&h, layer, uid);
    assert_eq!(after.vertices[3], before.vertices[3], "the newly selected point is not dragged: {after:?}");
    assert_ne!(after.vertices[1], before.vertices[1], "the drag moved its own point before the change");
}

#[test]
fn pen_motion_key_drag_stops_when_the_key_list_shifts() {
    let (mut h, box_id) = box_with_motion_path([500.0, 100.0], 1.0);
    h.state_mut().session.execute("prop.addKey", json!({"layer": box_id.0, "path": "transform/position", "time": 1.0, "value": [300, 100, 0]})).unwrap();
    h.state_mut().ui.tool = Tool::Pen;
    h.run_steps(3);
    let (from, to) = (screen(&h, [300.0, 100.0]), screen(&h, [300.0, 300.0]));
    pen_gesture_with_an_edit(&mut h, from, to, egui::Modifiers::NONE, 4, |s| delete_key(s, box_id, "transform/position", 0.0));
    let keys = position_keys(&h, box_id, "transform/position");
    assert_eq!(keys.len(), 2, "{keys:?}");
    assert_eq!(keys[1].1, [500.0, 100.0, 0.0], "the key that slid into the dragged one's slot keeps its value");
}

#[test]
fn pen_grouped_motion_key_drag_stops_when_a_layer_is_locked() {
    let (mut h, box_id) = box_with_motion_path([500.0, 100.0], 1.0);
    let plate = h.state().session.active_comp().unwrap().layers.iter().find(|l| l.name == "Plate").unwrap().id;
    let s = &mut h.state_mut().session;
    for (time, value) in [(0.0, [320.0, 180.0, 0.0]), (2.0, [320.0, 250.0, 0.0])] {
        s.execute("prop.addKey", json!({"layer": plate.0, "path": "transform/position", "time": time, "value": value})).unwrap();
    }
    s.execute("layer.select", json!({"layers": [box_id.0, plate.0]})).unwrap();
    let prop = |s: &Session, l: LayerId| s.active_comp().unwrap().layer(l).unwrap().props.prop("transform/position").unwrap().uid;
    let keys = json!([{"layer": box_id.0, "prop": prop(s, box_id), "time": 2.0}, {"layer": plate.0, "prop": prop(s, plate), "time": 2.0}]);
    s.execute("keys.select", json!({"keys": keys})).unwrap();
    h.state_mut().ui.tool = Tool::Pen;
    h.run_steps(3);
    let mut at_lock = None;
    let (from, to) = (screen(&h, [500.0, 100.0]), screen(&h, [500.0, 300.0]));
    pen_gesture_with_an_edit(&mut h, from, to, egui::Modifiers::NONE, 4, |s| {
        s.execute("layer.setSwitch", json!({"layers": [plate.0], "switch": "locked", "value": true})).unwrap();
        at_lock = Some(s.project.clone());
    });
    let at_lock = at_lock.unwrap();
    let moved = position_keys(&h, box_id, "transform/position")[1].1;
    let locked_value = at_lock.comps().find_map(|(_, c)| c.layer(box_id)).unwrap().props.prop("transform/position").unwrap().keys[1].value.as_vec3();
    assert_ne!(locked_value, [500.0, 100.0, 0.0], "the group moved before the lock");
    assert_eq!(moved, locked_value, "the rest of the group stops with the locked layer");
}

fn locked_pen_mask(open: bool) -> (Harness<'static, EffectcraftApp>, u64, u64) {
    let (mut h, layer, _) = pen_target("mask", 30.0);
    let s = &mut h.state_mut().session;
    let uid =
        s.execute("mask.new", json!({"layer": layer, "vertices": [[200, 150], [400, 150], [400, 300]], "closed": !open})).unwrap()["mask"].as_u64().unwrap();
    s.execute("layer.mask.lock", json!({"layer": layer, "mask": uid, "value": true})).unwrap();
    s.state.selected_vertices.clear();
    h.run_steps(3);
    (h, layer, uid)
}

#[test]
fn pen_leaves_a_locked_mask_alone_but_shows_it() {
    let presses: [(&str, [f32; 2], [f32; 2], egui::Modifiers); 5] = [
        ("drag a point", [400.0, 150.0], [450.0, 200.0], egui::Modifiers::NONE),
        ("Ctrl/Cmd-click a point", [400.0, 150.0], [400.0, 150.0], egui::Modifiers::COMMAND),
        ("Alt-click a point", [400.0, 150.0], [400.0, 150.0], egui::Modifiers::ALT),
        ("Alt-drag a point", [400.0, 150.0], [450.0, 200.0], egui::Modifiers::ALT),
        ("click a segment", [300.0, 150.0], [300.0, 150.0], egui::Modifiers::NONE),
    ];
    for (what, from, to, modifiers) in presses {
        let (mut h, layer, uid) = locked_pen_mask(false);
        assert!(h.state().auto.find(&format!("viewer.mask.{uid}.vertex.1")).is_some(), "the locked mask's points are shown");
        let before = path_by_uid(&h, layer, uid);
        let (from, to) = (screen(&h, from), screen(&h, to));
        pen_gesture_with_an_edit(&mut h, from, to, modifiers, 8, |_| {});
        assert_eq!(path_by_uid(&h, layer, uid), before, "{what}: the locked mask is unchanged");
    }
    let (mut h, layer, uid) = locked_pen_mask(true);
    let before = path_by_uid(&h, layer, uid);
    let (end, next) = (screen(&h, [400.0, 300.0]), screen(&h, [250.0, 320.0]));
    click(&mut h, end);
    click(&mut h, next);
    assert_eq!(path_by_uid(&h, layer, uid), before, "a click on its open end does not resume it");
}

#[test]
fn pen_does_not_drag_a_selection_that_holds_locked_mask_points() {
    let (mut h, layer, unlocked) = pen_target("mask", 300.0);
    let locked = h.state_mut().session.execute("mask.new", json!({"layer": layer, "vertices": [[500, 150], [600, 150], [600, 300]], "closed": true})).unwrap()
        ["mask"]
        .as_u64()
        .unwrap();
    let s = &mut h.state_mut().session;
    s.execute("layer.mask.lock", json!({"layer": layer, "mask": locked, "value": true})).unwrap();
    s.execute("mask.selectVertices", json!({"vertices": [{"layer": layer, "mask": unlocked, "index": 1}, {"layer": layer, "mask": locked, "index": 0}]}))
        .unwrap();
    h.run_steps(3);
    let before = path_by_uid(&h, layer, locked);
    let from = rect(&h, &format!("viewer.mask.{unlocked}.vertex.1")).center();
    drag(&mut h, from, from + vec2(30.0, 30.0));
    assert_eq!(path_by_uid(&h, layer, locked), before, "the locked mask's selected point stays");
}

#[test]
fn pen_refused_shift_press_adds_nothing_to_the_selection() {
    let (mut h, layer, unlocked) = pen_target("mask", 300.0);
    let locked = h.state_mut().session.execute("mask.new", json!({"layer": layer, "vertices": [[500, 150], [600, 150], [600, 300]], "closed": true})).unwrap()
        ["mask"]
        .as_u64()
        .unwrap();
    let s = &mut h.state_mut().session;
    s.execute("layer.mask.lock", json!({"layer": layer, "mask": locked, "value": true})).unwrap();
    s.execute("mask.selectVertices", json!({"vertices": [{"layer": layer, "mask": locked, "index": 0}]})).unwrap();
    h.run_steps(3);
    let before = h.state().session.state.selected_vertices.len();
    let from = rect(&h, &format!("viewer.mask.{unlocked}.vertex.1")).center();
    pen_gesture_with_an_edit(&mut h, from, from + vec2(30.0, 30.0), egui::Modifiers { shift: true, ..Default::default() }, 99, |_| {});
    let selected = &h.state().session.state.selected_vertices;
    assert_eq!(selected.len(), before, "the refused press leaves the selection as it was: {selected:?}");
    assert!(!selected.iter().any(|v| v.mask == unlocked), "the pressed point is not added");
}

#[test]
fn pen_point_drag_survives_a_revision_that_changes_nothing_in_the_comp() {
    let (mut h, layer, uid) = pen_target("mask", 300.0);
    let before = path_by_uid(&h, layer, uid);
    let from = rect(&h, &format!("viewer.mask.{uid}.vertex.1")).center();
    // Background jobs, footage reloads and render-queue updates move the revision like this.
    pen_gesture_with_an_edit(&mut h, from, from + vec2(40.0, 40.0), egui::Modifiers::NONE, 4, |s| s.bump());
    let after = path_by_uid(&h, layer, uid);
    assert_ne!(after.vertices[1], before.vertices[1], "the drag went on past the revision: {after:?}");
}

#[test]
fn pen_alt_released_mid_tangent_drag_keeps_the_one_sided_pull() {
    let (mut h, layer, uid) = pen_target("mask", 300.0);
    let s = &mut h.state_mut().session;
    s.execute("mask.setVertex", json!({"layer": layer, "mask": uid, "index": 0, "out": [40, 0], "in": [-40, 0]})).unwrap();
    s.execute("mask.selectVertices", json!({"vertices": [{"layer": layer, "mask": uid, "index": 0}]})).unwrap();
    h.run_steps(2);
    let z = rect(&h, "viewer.comp").width() / 640.0;
    let from = rect(&h, &format!("viewer.mask.{uid}.vertex.0")).center() + vec2(40.0 * z, 0.0);
    let to = from + vec2(0.0, 30.0);
    let before = path_by_uid(&h, layer, uid);
    let alt = egui::Modifiers { alt: true, ..Default::default() };
    h.input_mut().events.push(Event::ModifiersChanged(alt));
    h.input_mut().events.push(Event::PointerMoved(from));
    h.step();
    h.input_mut().events.push(Event::PointerButton { pos: from, button: egui::PointerButton::Primary, pressed: true, modifiers: alt });
    h.step();
    for i in 1..=8 {
        // Alt is let go half way: the drag stays one-sided, as the pointer shown at the press said.
        if i == 4 {
            h.input_mut().events.push(Event::ModifiersChanged(egui::Modifiers::NONE));
        }
        h.input_mut().events.push(Event::PointerMoved(from + (to - from) * (i as f32 / 8.0)));
        h.step();
    }
    h.input_mut().events.push(Event::PointerButton { pos: to, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE });
    h.run_steps(2);
    let after = path_by_uid(&h, layer, uid);
    assert!(after.out_tangents[0][1] > before.out_tangents[0][1], "the handle followed: {after:?}");
    assert_eq!(after.in_tangents[0], before.in_tangents[0], "the press was Alt: the other side stays");
}

#[test]
fn pen_alt_shift_drag_on_a_separated_key_adds_nothing_to_the_selection() {
    let (mut h, box_id) = box_with_motion_path([500.0, 100.0], 1.0);
    h.state_mut().session.execute("prop.separateDimensions", json!({"layer": box_id.0, "value": true})).unwrap();
    h.state_mut().ui.tool = Tool::Pen;
    h.run_steps(3);
    // A plain click on the last key selects its X and Y keys; the Alt+Shift press on the first key
    // is a click too, so it replaces that selection, and its drag must not add to it.
    let last = screen(&h, [500.0, 100.0]);
    click(&mut h, last);
    assert_eq!(h.state().session.state.selected_keys.len(), 2, "the click selects the key's X and Y");
    let first = position_keys(&h, box_id, "transform/position")[0].1;
    let (from, to) = (screen(&h, [first[0] as f32, first[1] as f32]), screen(&h, [first[0] as f32, first[1] as f32 + 100.0]));
    let alt_shift = egui::Modifiers { alt: true, shift: true, ..Default::default() };
    pen_gesture_with_an_edit(&mut h, from, to, alt_shift, 99, |_| {});
    assert_eq!(h.state().session.state.selected_keys.len(), 2, "the drag replaces the selection as its click does");
}

#[test]
fn pen_adds_a_motion_key_where_the_motion_path_crosses_a_shape_path() {
    let (mut h, box_id) = box_with_motion_path([500.0, 100.0], 1.0);
    let s = &mut h.state_mut().session;
    let r = s
        .execute("shape.newPath", json!({"vertices": [[300, 20], [300, 180]], "closed": false, "space": "comp", "stroke": "#ffffff", "strokeWidth": 2}))
        .unwrap();
    let (shape, path) = (r["layer"].as_u64().unwrap(), r["path"].as_u64().unwrap());
    s.execute("layer.select", json!({"layers": [box_id.0, shape]})).unwrap();
    h.state_mut().ui.tool = Tool::Pen;
    h.run_steps(3);
    let before = path_by_uid(&h, shape, path);
    let keys =
        |h: &Harness<'_, EffectcraftApp>| h.state().session.active_comp().unwrap().layer(box_id).unwrap().props.prop("transform/position").unwrap().keys.len();
    let crossing = screen(&h, [300.0, 100.0]);
    click_with(&mut h, crossing, egui::Modifiers::NONE);
    assert_eq!(keys(&h), 3, "the motion path gets a key");
    assert_eq!(path_by_uid(&h, shape, path), before, "the shape path keeps its points");
}

#[test]
fn pen_alt_on_a_separated_motion_key_selects_it() {
    let (mut h, box_id) = box_with_motion_path([500.0, 100.0], 1.0);
    h.state_mut().session.execute("prop.separateDimensions", json!({"layer": box_id.0, "value": true})).unwrap();
    h.state_mut().ui.tool = Tool::Pen;
    h.run_steps(3);
    let key = screen(&h, [500.0, 100.0]);
    assert_eq!(cursor_at(&mut h, key, egui::Modifiers::ALT), egui::CursorIcon::Move, "no Convert glyph: there is nothing to convert");
    let layer = h.state().session.active_comp().unwrap().layer(box_id).unwrap().clone();
    let axis = |path: &str| layer.props.prop(path).unwrap().uid;
    let (x, y) = (axis("transform/positionX"), axis("transform/positionY"));
    click_with(&mut h, key, egui::Modifiers::ALT);
    let mut selected: Vec<u64> = h.state().session.state.selected_keys.iter().map(|k| k.prop).collect();
    selected.sort_unstable();
    assert_eq!(selected, [x.min(y), x.max(y)], "the press selects the X and Y keys, as the pointer says");
}

/// A straight two-key motion path shows Bezier handles at both keys, and dragging one pulls the
/// path into a curve (#290).
#[test]
fn a_straight_motion_path_has_handles_to_curve_it() {
    let (mut h, box_id) = box_with_motion_path([400.0, 100.0], 1.0);
    h.run_steps(3);
    let (out0, in1) = (format!("viewer.motionPath.{}.0.out", box_id.0), format!("viewer.motionPath.{}.1.in", box_id.0));
    assert!(h.state().auto.find(&in1).is_some(), "the second key has a handle");
    // The first key's auto-Bezier handle lies a sixth of the way along the path, as After Effects
    // puts it: drag it down 150 px.
    let from = rect(&h, &out0).center();
    assert!(from.distance(screen(&h, [150.0, 100.0])) < 2.0, "{from:?}");
    let to = screen(&h, [150.0, 250.0]);
    drag(&mut h, from, to);
    let p = h.state().session.active_comp().unwrap().layer(box_id).unwrap().props.prop("transform/position").unwrap().clone();
    assert!(!p.keys[0].spatial_auto);
    let t = p.keys[0].spatial_out;
    assert!((t[0] - 50.0).abs() < 2.0 && (t[1] - 150.0).abs() < 2.0, "{t:?}");
    let mid = p.value_at(effectcraft_engine::time::Tick::from_seconds_f64(1.0)).as_vec3();
    assert!(mid[1] > 130.0, "the path curves: {mid:?}");
}

#[test]
fn graph_editor_transform_box_scales_selected_keys_in_time() {
    let mut h = harness();
    let box_id: LayerId = h.state().session.active_comp().unwrap().layers[0].id;
    let s = &mut h.state_mut().session;
    s.execute("layer.select", json!({"layers": [box_id.0]})).unwrap();
    for (t, v) in [(0.0, 0.0), (1.0, 50.0), (2.0, 100.0)] {
        s.execute("prop.addKey", json!({"layer": box_id.0, "path": "transform/opacity", "time": t, "value": v})).unwrap();
    }
    let uid = s.active_comp().unwrap().layer(box_id).unwrap().props.prop("transform/opacity").unwrap().uid;
    s.execute("prop.select", json!({"layer": box_id.0, "prop": uid})).unwrap();
    let keys: Vec<_> = [0.0, 1.0, 2.0].iter().map(|t| json!({"layer": box_id.0, "prop": uid, "time": t})).collect();
    s.execute("keys.select", json!({"keys": keys})).unwrap();
    h.state_mut().ui.timeline.graph_editor = true;
    h.run_steps(4);
    let r = rect(&h, "timeline.graph.transformBox.5");
    let k0 = rect(&h, &format!("timeline.graph.key.{uid}.0.0")).center();
    let k2 = rect(&h, &format!("timeline.graph.key.{uid}.0.2")).center();
    let to = r.center() + vec2((k2.x - k0.x) * 0.5, 0.0);
    drag(&mut h, r.center(), to);
    let p = h.state().session.active_comp().unwrap().layer(box_id).unwrap().props.prop("transform/opacity").unwrap().clone();
    let ts: Vec<f64> = p.keys.iter().map(|k| k.time.seconds()).collect();
    assert_eq!(ts[0], 0.0);
    assert!(ts[2] > 2.5 && ts[2] < 3.5, "{ts:?}");
    assert_eq!(p.keys.iter().map(|k| k.value.as_f64()).collect::<Vec<_>>(), vec![0.0, 50.0, 100.0]);
    let undo = h.state().session.history.undo.iter().filter(|(l, _)| l == "Transform Keyframes").count();
    assert_eq!(undo, 1, "one undo step per drag");
}

#[test]
fn timeline_alt_drag_scales_a_key_group_in_time() {
    let mut h = harness();
    let box_id: LayerId = h.state().session.active_comp().unwrap().layers[0].id;
    let s = &mut h.state_mut().session;
    s.execute("layer.select", json!({"layers": [box_id.0]})).unwrap();
    for (t, v) in [(0.0, 0.0), (1.0, 50.0), (2.0, 100.0)] {
        s.execute("prop.addKey", json!({"layer": box_id.0, "path": "transform/opacity", "time": t, "value": v})).unwrap();
    }
    let uid = s.active_comp().unwrap().layer(box_id).unwrap().props.prop("transform/opacity").unwrap().uid;
    s.execute("keys.selectAll", json!({"layers": [box_id.0]})).unwrap();
    let ctx = h.ctx.clone();
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "timeline.reveal.opacity", json!({})).unwrap();
    h.run_steps(4);
    let mut ks: Vec<Pos2> =
        h.state().auto.query(&format!("timeline.key.{uid}.")).iter().map(|e| pos2(e.rect[0] + e.rect[2] / 2.0, e.rect[1] + e.rect[3] / 2.0)).collect();
    ks.sort_by(|a, b| a.x.total_cmp(&b.x));
    assert_eq!(ks.len(), 3, "{ks:?}");
    let (k0, k2) = (ks[0], ks[2]);
    // Alt-drag the last key to where 3 s would be: the group scales by 1.5 about the first key.
    let to = pos2(k0.x + (k2.x - k0.x) * 1.5, k2.y);
    let alt = egui::Modifiers { alt: true, ..Default::default() };
    h.input_mut().events.push(Event::PointerMoved(k2));
    h.step();
    h.input_mut().events.push(Event::ModifiersChanged(alt));
    h.input_mut().events.push(Event::PointerButton { pos: k2, button: egui::PointerButton::Primary, pressed: true, modifiers: alt });
    h.step();
    for i in 1..=8 {
        h.input_mut().events.push(Event::PointerMoved(k2 + (to - k2) * (i as f32 / 8.0)));
        h.step();
    }
    h.input_mut().events.push(Event::PointerButton { pos: to, button: egui::PointerButton::Primary, pressed: false, modifiers: alt });
    h.run_steps(2);
    let p = h.state().session.active_comp().unwrap().layer(box_id).unwrap().props.prop("transform/opacity").unwrap().clone();
    let ts: Vec<f64> = p.keys.iter().map(|k| k.time.seconds()).collect();
    assert_eq!(ts.len(), 3);
    assert_eq!(ts[0], 0.0);
    assert!((ts[2] - 3.0).abs() < 0.1 && (ts[1] - 1.5).abs() < 0.1, "{ts:?}");
}

#[test]
fn mask_feather_tool_adds_and_drags_feather_points() {
    let mut h = harness();
    // A mask on the Box (80×80 at the comp centre, comp 280…360 × 140…220): layer 10…70.
    let (box_id, mask) = {
        let s = &mut h.state_mut().session;
        let b = s.active_comp().unwrap().layers.iter().find(|l| l.name == "Box").unwrap().id;
        let m = s.execute("mask.new", json!({"layer": b.0, "vertices": [[10, 10], [70, 10], [70, 70], [10, 70]], "closed": true})).unwrap()["mask"]
            .as_u64()
            .unwrap();
        s.execute("layer.select", json!({"layers": [b.0]})).unwrap();
        (b, m)
    };
    h.state_mut().ui.tool = Tool::MaskFeather;
    h.run_steps(3);
    // Press on the top edge (comp 320,150) and drag 12 px up: an outer feather point of ≈12 px.
    let from = screen(&h, [320.0, 150.0]);
    let z = rect(&h, "viewer.comp").width() / 640.0;
    drag(&mut h, from, from - vec2(0.0, 12.0 * z));
    let pts = h.state_mut().session.execute("mask.featherPoint.list", json!({"layer": box_id.0, "mask": mask})).unwrap();
    let r = pts["points"][0]["radius"].as_f64().unwrap();
    assert!((r - 12.0).abs() < 1.5, "{pts}");
    assert_eq!(pts["points"][0]["segment"], json!(0));
    // The handle is registered; dragging it inwards makes it an inner feather point.
    h.run_steps(2);
    let handle = rect(&h, &format!("viewer.mask.{mask}.feather.0")).center();
    let to = screen(&h, [320.0, 160.0]);
    drag(&mut h, handle, to);
    let pts = h.state_mut().session.execute("mask.featherPoint.list", json!({"layer": box_id.0, "mask": mask})).unwrap();
    let r = pts["points"][0]["radius"].as_f64().unwrap();
    assert!((r + 10.0).abs() < 1.5, "{pts}");
    assert_eq!(pts["points"].as_array().unwrap().len(), 1);
    // One drag = one undo step each.
    h.state_mut().session.execute("edit.undo", json!({})).unwrap();
    let pts = h.state_mut().session.execute("mask.featherPoint.list", json!({"layer": box_id.0, "mask": mask})).unwrap();
    assert!(pts["points"][0]["radius"].as_f64().unwrap() > 0.0);
}

#[test]
fn region_of_interest_resizes_by_its_handles() {
    let mut h = harness();
    h.state_mut().session.execute("view.setRegionOfInterest", json!({"rect": [100, 50, 200, 200]})).unwrap();
    h.run_steps(3);
    // Bottom-right corner (handle 2) to (400, 300): the top-left stays.
    let c = rect(&h, "viewer.regionOfInterest.handle.2").center();
    let to = screen(&h, [400.0, 300.0]);
    drag(&mut h, c, to);
    let r = h.state().session.state.region_of_interest.expect("roi");
    assert!((r[0] - 100.0).abs() <= 1.0 && (r[1] - 50.0).abs() <= 1.0 && (r[2] - 300.0).abs() <= 2.0 && (r[3] - 250.0).abs() <= 2.0, "{r:?}");
    // The left edge (handle 7) only moves x.
    h.run_steps(2);
    let c = rect(&h, "viewer.regionOfInterest.handle.7").center();
    let to = pos2(screen(&h, [150.0, 0.0]).x, c.y + 40.0);
    drag(&mut h, c, to);
    let r = h.state().session.state.region_of_interest.expect("roi");
    assert!((r[0] - 150.0).abs() <= 1.0 && (r[1] - 50.0).abs() <= 1.0 && (r[2] - 250.0).abs() <= 2.0 && (r[3] - 250.0).abs() <= 2.0, "{r:?}");
}

#[test]
fn pan_behind_snaps_the_anchor_point() {
    let mut h = harness();
    h.state_mut().session.execute("view.snapping", json!({"value": true})).unwrap();
    let box_id = h.state().session.active_comp().unwrap().layers[0].id;
    h.state_mut().session.execute("prop.set", json!({"layer": box_id.0, "path": "transform/position", "value": [100, 100, 0]})).unwrap();
    h.state_mut().session.execute("layer.select", json!({"layers": [box_id.0]})).unwrap();
    h.state_mut().ui.tool = Tool::PanBehind;
    h.run_steps(2);
    // Drag the anchor (at the box centre) to 3 px from the comp centre: it snaps there, and the
    // position follows so the box doesn't move.
    let (from, to) = (screen(&h, [100.0, 100.0]), screen(&h, [323.0, 182.0]));
    hold_drag(&mut h, from, to, Default::default());
    let (p, a) = position_and_anchor(&h, box_id);
    assert!((p[0] - 320.0).abs() < 0.01 && (p[1] - 180.0).abs() < 0.01, "anchor point snapped to the comp centre: {p:?}");
    assert!((a[0] - 260.0).abs() < 0.01 && (a[1] - 120.0).abs() < 0.01, "{a:?}");
}

/// #3229: Pan Behind Shift-dragging the anchor point along x past another layer's corner a few
/// pixels off the axis lines it up with the corner's x and keeps it on the axis (it used to jump
/// onto the corner).
#[test]
fn pan_behind_shift_drag_snaps_the_anchor_along_its_axis_only() {
    let mut h = harness();
    h.state_mut().session.execute("view.snapping", json!({"value": true})).unwrap();
    let box_id = h.state().session.active_comp().unwrap().layers[0].id;
    // A 100×100 target at x 450–550, y -3–97: its bottom left corner at (450, 97), 3 px above
    // the anchor point's row. The anchor point (100, 100) sits 10 px above the box's centre, so
    // none of the box's own lines runs along that row.
    let target = h.state_mut().session.execute("layer.newSolid", json!({"name": "Target", "color": "#20e040", "width": 100, "height": 100})).unwrap()["layer"]
        .as_u64()
        .unwrap();
    let s = &mut h.state_mut().session;
    s.execute("prop.set", json!({"layer": target, "path": "transform/position", "value": [500, 47, 0]})).unwrap();
    s.execute("prop.set", json!({"layer": box_id.0, "path": "transform/anchor", "value": [40, 30, 0]})).unwrap();
    s.execute("prop.set", json!({"layer": box_id.0, "path": "transform/position", "value": [100, 100, 0]})).unwrap();
    s.execute("layer.select", json!({"layers": [box_id.0]})).unwrap();
    h.state_mut().ui.tool = Tool::PanBehind;
    h.run_steps(2);
    // Shift-drag the anchor right (and a pixel down) to 2 px short of the corner's x. The drag
    // starts in small steps (Pan Behind picks the layer where the drag starts, still inside the
    // box) and holds the end point (the gesture applies the previous frame's pointer).
    let path = [screen(&h, [100.0, 100.0]), screen(&h, [110.0, 100.0]), screen(&h, [448.0, 101.0]), screen(&h, [448.0, 101.0])];
    drag_path(&mut h, &path, egui::Modifiers::SHIFT);
    let (p, a) = position_and_anchor(&h, box_id);
    assert!((p[0] - 450.0).abs() < 0.01 && (a[0] - 390.0).abs() < 0.01, "the anchor point lines up with the corner: {p:?} {a:?}");
    assert!((p[1] - 100.0).abs() < 1e-6 && (a[1] - 30.0).abs() < 1e-6, "and stays on the axis: {p:?} {a:?}");
}

/// Issue #147: Pan Behind snaps the anchor to its own layer's corners, edge midpoints and centre
/// (only the anchor itself is left out: the box stays put while the anchor moves).
#[test]
fn pan_behind_snaps_the_anchor_to_its_own_layer() {
    let mut h = harness();
    h.state_mut().session.execute("view.snapping", json!({"value": true})).unwrap();
    let box_id = h.state().session.active_comp().unwrap().layers[0].id;
    h.state_mut().session.execute("prop.set", json!({"layer": box_id.0, "path": "transform/position", "value": [100, 100, 0]})).unwrap();
    h.state_mut().session.execute("layer.select", json!({"layers": [box_id.0]})).unwrap();
    h.state_mut().ui.tool = Tool::PanBehind;
    h.run_steps(2);
    // The 80×80 box spans (60, 60)–(140, 140). Its anchor, dragged to 3 px from the top-left
    // corner, lands on it.
    let (from, to) = (screen(&h, [100.0, 100.0]), screen(&h, [63.0, 62.0]));
    hold_drag(&mut h, from, to, Default::default());
    let (p, a) = position_and_anchor(&h, box_id);
    assert!(a[0].abs() < 0.01 && a[1].abs() < 0.01, "anchor point snapped to the corner: {a:?}");
    assert!((p[0] - 60.0).abs() < 0.01 && (p[1] - 60.0).abs() < 0.01, "the box stays put: {p:?}");
    // And back to near the centre: it snaps there.
    let (from, to) = (screen(&h, [61.0, 61.0]), screen(&h, [103.0, 98.0]));
    hold_drag(&mut h, from, to, Default::default());
    let (p, a) = position_and_anchor(&h, box_id);
    assert!((a[0] - 40.0).abs() < 0.01 && (a[1] - 40.0).abs() < 0.01, "anchor point snapped to the centre: {a:?}");
    assert!((p[0] - 100.0).abs() < 0.01 && (p[1] - 100.0).abs() < 0.01, "{p:?}");
}

#[test]
fn pan_behind_alt_moves_the_anchor_alone_and_shift_constrains() {
    let mut h = harness();
    let box_id = h.state().session.active_comp().unwrap().layers[0].id;
    h.state_mut().session.execute("prop.set", json!({"layer": box_id.0, "path": "transform/position", "value": [100, 100, 0]})).unwrap();
    h.state_mut().session.execute("layer.select", json!({"layers": [box_id.0]})).unwrap();
    h.state_mut().session.execute("view.snapping", json!({"value": false})).unwrap();
    h.state_mut().ui.tool = Tool::PanBehind;
    h.run_steps(2);
    let close = |a: [f64; 3], b: [f64; 2]| (a[0] - b[0]).abs() < 0.01 && (a[1] - b[1]).abs() < 0.01;
    let (from, to) = (screen(&h, [100.0, 100.0]), screen(&h, [120.0, 105.0]));
    hold_drag(&mut h, from, to, egui::Modifiers::ALT);
    let (p, a) = position_and_anchor(&h, box_id);
    assert!(close(a, [60.0, 45.0]) && close(p, [100.0, 100.0]), "Alt moves the anchor point alone: {a:?} {p:?}");
    h.state_mut().session.execute("prop.set", json!({"layer": box_id.0, "path": "transform/anchor", "value": [40, 40, 0]})).unwrap();
    h.run_steps(2);
    let (from, to) = (screen(&h, [100.0, 100.0]), screen(&h, [130.0, 110.0]));
    hold_drag(&mut h, from, to, egui::Modifiers::SHIFT);
    let (p, a) = position_and_anchor(&h, box_id);
    assert!(close(a, [70.0, 40.0]) && close(p, [130.0, 100.0]), "Shift keeps to x: {a:?} {p:?}");
}

/// Drag from `from` to `to` with `modifiers` held, holding the end point a frame (the viewer's
/// gestures apply the pointer of the previous frame).
fn hold_drag(h: &mut Harness<'_, EffectcraftApp>, from: Pos2, to: Pos2, modifiers: egui::Modifiers) {
    h.input_mut().events.push(Event::ModifiersChanged(modifiers));
    h.input_mut().events.push(Event::PointerMoved(from));
    h.input_mut().events.push(Event::PointerButton { pos: from, button: egui::PointerButton::Primary, pressed: true, modifiers });
    h.step();
    for i in 1..=10 {
        h.input_mut().events.push(Event::PointerMoved(from + (to - from) * (i.min(8) as f32 / 8.0)));
        h.step();
    }
    h.input_mut().events.push(Event::PointerButton { pos: to, button: egui::PointerButton::Primary, pressed: false, modifiers });
    h.run_steps(2);
    h.input_mut().events.push(Event::ModifiersChanged(Default::default()));
    h.step();
}

/// A layer's Position and Anchor Point.
fn position_and_anchor(h: &Harness<'_, EffectcraftApp>, layer: LayerId) -> ([f64; 3], [f64; 3]) {
    let l = h.state().session.active_comp().unwrap().layer(layer).unwrap().clone();
    (l.props.prop("transform/position").unwrap().value.as_vec3(), l.props.prop("transform/anchor").unwrap().value.as_vec3())
}

#[test]
fn reference_axes_toggle_from_the_grid_menu() {
    let mut h = harness();
    let box_id = h.state().session.active_comp().unwrap().layers[0].id;
    h.state_mut().session.execute("layer.setSwitch", json!({"layers": [box_id.0], "switch": "threeD", "value": true})).unwrap();
    h.run_steps(3);
    assert!(h.state().auto.find("viewer.referenceAxes").is_some(), "on by default (Settings ▸ 3D)");
    assert_eq!(h.state().auto.query("viewer.referenceAxes").len(), 1);
    let g = rect(&h, "viewer.grid").center();
    click(&mut h, g);
    h.run_steps(2);
    let item = rect(&h, "viewer.gridItem.6").center();
    click(&mut h, item);
    h.run_steps(3);
    assert!(h.state().auto.find("viewer.referenceAxes").is_none());
}

/// A Box layer pinned with two Position pins and a Bend pin in the middle (Bend tool active).
fn puppet_harness() -> (Harness<'static, EffectcraftApp>, u64, u64) {
    let mut h = harness();
    let s = &mut h.state_mut().session;
    // No full-frame Plate behind the Box: the comp around the Box is empty, like the canvas
    // around a character.
    s.execute("edit.clear", json!({"layers": ["Plate"]})).unwrap();
    s.execute("layer.select", json!({"layers": ["Box"]})).unwrap();
    let id = s.state.selected_layers[0].0;
    s.execute("puppet.addPin", json!({"layer": id, "position": [10, 40]})).unwrap();
    s.execute("puppet.addPin", json!({"layer": id, "position": [70, 40]})).unwrap();
    let bend = s.execute("puppet.addPin", json!({"layer": id, "kind": "bend", "position": [40, 40]})).unwrap()["pin"].as_u64().unwrap();
    h.state_mut().ui.tool = Tool::PuppetBend;
    h.run_steps(3);
    (h, id, bend)
}

fn pin_value(h: &Harness<'_, EffectcraftApp>, layer: u64, pin: u64, prop: &str) -> f64 {
    let l = h.state().session.active_comp().unwrap().layer(LayerId(layer)).unwrap().clone();
    l.props.find_group(pin).unwrap().get(prop).unwrap().value.as_f64()
}

#[test]
fn puppet_bend_pin_rotates_by_its_ring_and_scales_by_its_square() {
    let (mut h, id, bend) = puppet_harness();
    let center = rect(&h, &format!("viewer.puppetPin.{bend}")).center();
    let ring = rect(&h, &format!("viewer.puppetPin.{bend}.rotate")).center();
    let square = rect(&h, &format!("viewer.puppetPin.{bend}.scale")).center();
    // At 0° the square is on the right of the ring, the rotate target opposite it.
    assert!(square.x > center.x + 7.0 && (square.y - center.y).abs() < 0.5, "{square:?} {center:?}");
    // Drag the ring a quarter turn clockwise (left → top): +90°, one undo step.
    let undo_before = h.state().session.history.undo.len();
    drag(&mut h, ring, center + vec2(0.0, -(center.x - ring.x)));
    let r = pin_value(&h, id, bend, "rotation");
    assert!((r - 90.0).abs() < 1.0, "rotation {r}");
    assert_eq!(h.state().session.history.undo.len(), undo_before + 1);
    // The square follows the rotation (now below the pin; the bend carries the pin itself a
    // little); dragging it twice as far from the pin scales 200 %.
    let center = rect(&h, &format!("viewer.puppetPin.{bend}")).center();
    let square = rect(&h, &format!("viewer.puppetPin.{bend}.scale")).center();
    assert!(square.y > center.y + 7.0, "{square:?}");
    drag(&mut h, square, center + (square - center) * 2.0);
    let sc = pin_value(&h, id, bend, "scale");
    assert!((sc - 200.0).abs() < 2.0, "scale {sc}");
}

#[test]
fn puppet_pin_click_selects_and_delete_removes_only_the_pins() {
    let (mut h, id, bend) = puppet_harness();
    let pin = |h: &Harness<'_, EffectcraftApp>| h.state().session.state.selected_props.iter().map(|(_, u)| *u).collect::<Vec<_>>();
    // Clicking a pin selects it (instead of adding a pin on top of it).
    let at = rect(&h, &format!("viewer.puppetPin.{bend}")).center();
    click(&mut h, at);
    assert_eq!(pin(&h), vec![bend]);
    let info = h.state_mut().session.execute("puppet.info", json!({"layer": id})).unwrap();
    assert_eq!(info["meshes"][0]["pins"].as_array().unwrap().len(), 3, "no pin added");
    // Delete removes the pin; the layer stays.
    h.input_mut().events.push(Event::Key { key: egui::Key::Delete, physical_key: None, pressed: true, repeat: false, modifiers: Default::default() });
    h.run_steps(2);
    let info = h.state_mut().session.execute("puppet.info", json!({"layer": id})).unwrap();
    assert_eq!(info["meshes"][0]["pins"].as_array().unwrap().len(), 2);
    assert!(h.state().session.active_comp().unwrap().layer(LayerId(id)).is_some());
}

/// The pins drawn in the viewer.
fn drawn_pins(h: &Harness<'_, EffectcraftApp>) -> Vec<u64> {
    h.state().auto.query("viewer.puppetPin.").iter().filter_map(|e| e.id.strip_prefix("viewer.puppetPin.")?.parse().ok()).collect()
}

fn pin_count(h: &Harness<'_, EffectcraftApp>, layer: u64) -> usize {
    let c = h.state().session.active_comp().unwrap();
    let fx = c.layer(LayerId(layer)).unwrap().effects().unwrap();
    fx.groups().flat_map(effectcraft_engine::effects::puppet::meshes).flat_map(effectcraft_engine::effects::puppet::pins).count()
}

/// The pins of the selected layer show with a Puppet tool whatever is selected in Effect Controls
/// or the Timeline, and again on coming back from another tool.
#[test]
fn puppet_pins_show_with_the_tool_whatever_effect_is_selected() {
    let (mut h, id, _) = puppet_harness();
    let all = drawn_pins(&h);
    assert_eq!(all.len(), 3);
    h.state_mut().session.execute("effect.apply", json!({"layer": id, "effect": "ec.blur.gaussian"})).unwrap();
    h.run_steps(3);
    assert_eq!(drawn_pins(&h), all, "another effect is selected");
    h.state_mut().session.state.selected_props.clear();
    h.run_steps(3);
    assert_eq!(drawn_pins(&h), all, "no effect is selected");
    h.state_mut().ui.tool = Tool::Selection;
    h.run_steps(3);
    assert!(drawn_pins(&h).is_empty(), "the Selection tool draws no pins");
    for tool in [Tool::Puppet, Tool::PuppetAdvanced, Tool::PuppetBend, Tool::PuppetStarch, Tool::PuppetOverlap] {
        h.state_mut().ui.tool = tool;
        h.run_steps(3);
        assert_eq!(drawn_pins(&h), all, "{tool:?}");
    }
}

/// Show Pins in the Tools bar hides the pins and brings them back. While they are hidden a click
/// or a drag where one is neither moves it nor stacks a new pin on it, with the mesh shown or not.
#[test]
fn show_pins_hides_the_puppet_pins_and_hidden_pins_are_not_edited() {
    for mesh in [true, false] {
        let (mut h, id, _) = puppet_harness();
        h.state_mut().session.execute("puppet.mesh", json!({"showMesh": mesh})).unwrap();
        h.state_mut().ui.tool = Tool::Puppet;
        h.run_steps(2);
        let all = drawn_pins(&h);
        let at = rect(&h, &format!("viewer.puppetPin.{}", all[0])).center();
        let toggle = rect(&h, "header.puppet.showPins").center();
        let checked = |h: &Harness<'_, EffectcraftApp>| h.get_by_role_and_label(egui::Role::CheckBox, "Show Pins").accesskit_node().toggled();
        assert_eq!(checked(&h), Some(egui::accesskit::Toggled::True), "named, with its state, for a screen reader");
        click(&mut h, toggle);
        h.run_steps(2);
        assert_eq!(checked(&h), Some(egui::accesskit::Toggled::False));
        assert!(drawn_pins(&h).is_empty(), "hidden");
        let revision = h.state().session.revision;
        click(&mut h, at);
        drag(&mut h, at, at + vec2(20.0, 10.0));
        assert_eq!(h.state().session.revision, revision, "nothing edited");
        assert_eq!(pin_count(&h, id), all.len());
        assert!(h.state().ui.status.contains("Show Pins"), "says why: {}", h.state().ui.status);
        click(&mut h, toggle);
        h.run_steps(2);
        assert_eq!(drawn_pins(&h), all, "shown again");
        assert!(h.state().ui.status.is_empty(), "the hint goes: {}", h.state().ui.status);
    }
}

/// Every Puppet effect of the layer shows its pins; clicking a pin of the second one selects it
/// (placing nothing), and pins placed next go to that effect.
#[test]
fn every_puppet_effect_shows_its_pins_and_a_clicked_pin_picks_its_effect() {
    let (mut h, id, _) = puppet_harness();
    h.state_mut().ui.tool = Tool::Puppet;
    let first = drawn_pins(&h);
    let puppets = |h: &Harness<'_, EffectcraftApp>| -> Vec<effectcraft_engine::project::PropGroup> {
        let c = h.state().session.active_comp().unwrap();
        c.layer(LayerId(id)).unwrap().effects().unwrap().groups().filter(|g| effectcraft_engine::effects::puppet::is_puppet(g)).cloned().collect()
    };
    h.state_mut().session.execute("effect.apply", json!({"layer": id, "effect": "ec.distort.puppet"})).unwrap();
    let fx = puppets(&h)[1].uid;
    h.state_mut().session.state.selected_props = vec![(LayerId(id), fx)];
    let second = h.state_mut().session.execute("puppet.addPin", json!({"layer": id, "position": [40, 15]})).unwrap()["pin"].as_u64().unwrap();
    assert!(puppets(&h)[1].find_group(second).is_some(), "placed in the selected effect");
    h.state_mut().session.state.selected_props.clear();
    for _ in 0..200 {
        h.run_steps(1);
        if drawn_pins(&h).len() > first.len() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let drawn = drawn_pins(&h);
    assert!(first.iter().all(|p| drawn.contains(p)) && drawn.contains(&second), "{drawn:?}");
    let before = pin_count(&h, id);
    let at = rect(&h, &format!("viewer.puppetPin.{second}")).center();
    click(&mut h, at);
    assert_eq!(h.state().session.state.selected_props, [(LayerId(id), second)]);
    assert_eq!(pin_count(&h, id), before, "no pin stacked on it");
    let was = puppets(&h);
    drag(&mut h, at, at + vec2(12.0, 0.0));
    assert_eq!(pin_count(&h, id), before, "dragged, not placed");
    let now = puppets(&h);
    assert_eq!(now[0], was[0], "the first effect's pins stay");
    let x = |fx: &effectcraft_engine::project::PropGroup| {
        fx.find_group(second).unwrap().get("position").unwrap().value_at(effectcraft_engine::time::Tick::ZERO).as_vec2()[0]
    };
    assert!(x(&now[1]) > x(&was[1]) + 5.0, "the clicked pin moved: {} to {}", x(&was[1]), x(&now[1]));
    let added = h.state_mut().session.execute("puppet.addPin", json!({"layer": id, "position": [20, 60]})).unwrap()["pin"].as_u64().unwrap();
    assert!(puppets(&h)[1].find_group(added).is_some(), "the next pin joins the clicked pin's effect");
}

/// Hiding the pins during a drag (`puppet.mesh` from a script or agent) ends it: the hidden pin
/// neither follows the pointer nor is recorded on release.
#[test]
fn hiding_the_pins_ends_a_puppet_drag_or_recording() {
    for modifiers in [egui::Modifiers::NONE, egui::Modifiers::COMMAND] {
        let (mut h, id, _) = puppet_harness();
        h.state_mut().ui.tool = Tool::Puppet;
        h.run_steps(2);
        let pin = drawn_pins(&h)[0];
        let time = h.state().session.time();
        let keys = pin_keys(&h, id, pin);
        let at = rect(&h, &format!("viewer.puppetPin.{pin}")).center();
        h.event(Event::ModifiersChanged(modifiers));
        h.event(Event::PointerMoved(at));
        h.event(Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed: true, modifiers });
        h.step();
        for i in 1..=4 {
            h.event(Event::PointerMoved(at + vec2(i as f32 * 5.0, 0.0)));
            h.step();
        }
        h.state_mut().session.execute("puppet.mesh", json!({"showPins": false})).unwrap();
        let held = puppet_pins(&mut h, id);
        let end = at + vec2(60.0, 30.0);
        h.event(Event::PointerMoved(end));
        h.step();
        h.event(Event::PointerButton { pos: end, button: egui::PointerButton::Primary, pressed: false, modifiers });
        h.run_steps(2);
        assert_eq!(puppet_pins(&mut h, id), held, "{modifiers:?}: the hidden pin stays");
        assert_eq!(pin_keys(&h, id, pin), keys, "{modifiers:?}: nothing recorded");
        assert_eq!(h.state().session.time(), time, "{modifiers:?}: a dropped recording leaves the current time");
        assert!(h.state().ui.status.contains("Show Pins"), "{modifiers:?}: says why: {}", h.state().ui.status);
    }
}

/// Another comp opened during a recording (a script or agent may do that between two frames) ends
/// it, with the pins hidden at the same time or not. The comps it moved the time of (the recorded
/// one, and the one opened, which nests it and is kept in sync) go back to where they were, also
/// when the pin is gone. One whose time was moved since keeps it, and so does another comp that
/// has the recorded one's id.
#[test]
fn a_recording_ends_when_another_comp_is_opened() {
    use effectcraft_engine::time::Tick;
    for case in ["pins hidden too", "both seen", "time moved there", "pin deleted", "comp replaced"] {
        let (mut h, id, _) = puppet_harness();
        let s = &mut h.state_mut().session;
        assert!(s.prefs.general.sync_time_related_items);
        let main = s.state.active_comp.unwrap();
        s.execute("comp.new", json!({"name": "Other", "width": 640, "height": 360, "duration": 4})).unwrap();
        let other = s.state.active_comp.unwrap();
        s.execute("layer.addItem", json!({"item": main.0})).unwrap();
        assert!(s.active_comp().unwrap().layers.iter().any(|l| matches!(l.source, effectcraft_engine::project::LayerSource::Comp { item } if item == main)));
        s.open_comp(main);
        h.state_mut().ui.tool = Tool::Puppet;
        h.run_steps(3);
        let (began, other_began) = (h.state().session.time_of(main), h.state().session.time_of(other));
        let pin = drawn_pins(&h)[0];
        let keys = pin_keys(&h, id, pin);
        let at = rect(&h, &format!("viewer.puppetPin.{pin}")).center();
        let modifiers = egui::Modifiers::COMMAND;
        h.event(Event::ModifiersChanged(modifiers));
        h.event(Event::PointerMoved(at));
        h.event(Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed: true, modifiers });
        h.step();
        for i in 1..=8 {
            h.event(Event::PointerMoved(at + vec2(i as f32 * 5.0, 0.0)));
            h.step();
        }
        assert_ne!(h.state().session.time_of(main), began, "recording");
        assert_ne!(h.state().session.time_of(other), other_began, "in sync");
        let s = &mut h.state_mut().session;
        let moved = Tick::from_seconds_f64(2.0);
        let (mut back, mut kept) = (began, other_began);
        s.open_comp(other);
        match case {
            "pins hidden too" => drop(s.execute("puppet.mesh", json!({"showPins": false})).unwrap()),
            "time moved there" => {
                kept = moved;
                s.state.times.insert(other, moved);
            }
            "pin deleted" => drop(s.execute("puppet.removePin", json!({"comp": main.0, "layer": id, "pin": pin})).unwrap()),
            "comp replaced" => {
                back = moved;
                std::sync::Arc::make_mut(&mut s.project).comp_mut(main).unwrap().layers.clear();
                s.state.times.insert(main, moved);
            }
            _ => {}
        }
        let end = at + vec2(60.0, 0.0);
        h.event(Event::PointerMoved(end));
        h.step();
        h.event(Event::PointerButton { pos: end, button: egui::PointerButton::Primary, pressed: false, modifiers });
        h.run_steps(2);
        assert_eq!(h.state().session.time_of(other), kept, "{case}: the comp opened goes back, or keeps the time it was given");
        assert_eq!(h.state().session.time_of(main), back, "{case}: so does the recorded one");
        assert!(!h.state().ui.status.is_empty(), "{case}: says why");
        if !matches!(case, "pin deleted" | "comp replaced") {
            h.state_mut().session.open_comp(main);
            assert_eq!(pin_keys(&h, id, pin), keys, "{case}: nothing recorded");
        }
    }
}

/// Closing the only comp open during a recording ends it too: the comp comes back at the time it
/// began, or at its last frame when it was shortened meanwhile, and the drag is over.
#[test]
fn a_recording_ends_when_its_comp_is_closed() {
    use effectcraft_engine::time::Tick;
    for shorten in [false, true] {
        let (mut h, id, _) = puppet_harness();
        let main = h.state().session.state.active_comp.unwrap();
        h.state_mut().session.set_time(Tick::from_seconds_f64(1.0));
        h.state_mut().ui.tool = Tool::Puppet;
        h.run_steps(3);
        let began = h.state().session.time_of(main);
        let pin = drawn_pins(&h)[0];
        let keys = pin_keys(&h, id, pin);
        let at = rect(&h, &format!("viewer.puppetPin.{pin}")).center();
        let modifiers = egui::Modifiers::COMMAND;
        h.event(Event::ModifiersChanged(modifiers));
        h.event(Event::PointerMoved(at));
        h.event(Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed: true, modifiers });
        h.step();
        for i in 1..=8 {
            h.event(Event::PointerMoved(at + vec2(i as f32 * 5.0, 0.0)));
            h.step();
        }
        assert_ne!(h.state().session.time_of(main), began, "recording");
        if shorten {
            h.state_mut().session.execute("comp.settings", json!({"comp": main.0, "duration": 0.5})).unwrap();
        }
        h.state_mut().session.execute("comp.close", json!({"comp": main.0})).unwrap();
        assert_eq!(h.state().session.state.active_comp, None);
        h.step();
        let last = h.state().session.project.comp(main).unwrap().last_frame_time();
        assert_eq!(h.state().session.time_of(main), began.min(last), "shorten {shorten}");
        assert_eq!(shorten, last < began);
        h.state_mut().session.open_comp(main);
        let end = at + vec2(60.0, 0.0);
        h.event(Event::PointerMoved(end));
        h.step();
        h.event(Event::PointerButton { pos: end, button: egui::PointerButton::Primary, pressed: false, modifiers });
        h.run_steps(2);
        assert_eq!(pin_keys(&h, id, pin), keys, "shorten {shorten}: nothing recorded");
    }
}

/// A selected pin deleted during a recording (by a script or agent), or turned into one that records
/// no motion, is left out: the dragged pin is still recorded. Without the dragged pin nothing is,
/// nor when the release is missed (the next press ends it), nor in a copy of the project opened
/// meanwhile. The current time goes back each time, but not the copy's own.
#[test]
fn a_recording_goes_on_without_a_pin_deleted_meanwhile() {
    for case in ["other deleted", "other starch", "dragged deleted", "release missed", "missed, then pressed", "copy opened"] {
        let (mut h, id, bend) = puppet_harness();
        h.state_mut().ui.tool = Tool::Puppet;
        h.run_steps(2);
        let pins: Vec<u64> = drawn_pins(&h).into_iter().filter(|p| *p != bend).collect();
        let (lead, other) = (pins[0], pins[1]);
        h.state_mut().session.execute("puppet.selectPins", json!({"layer": id, "pins": pins})).unwrap();
        let began = h.state().session.time();
        let at = rect(&h, &format!("viewer.puppetPin.{lead}")).center();
        let modifiers = egui::Modifiers::COMMAND;
        h.event(Event::ModifiersChanged(modifiers));
        h.event(Event::PointerMoved(at));
        h.event(Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed: true, modifiers });
        h.step();
        for i in 1..=8 {
            h.event(Event::PointerMoved(at + vec2(i as f32 * 5.0, 0.0)));
            h.step();
        }
        assert_ne!(h.state().session.time(), began, "recording");
        let mut opened = began;
        let s = &mut h.state_mut().session;
        if case == "other starch" {
            let l = s.active_comp().unwrap().layer(LayerId(id)).unwrap();
            let kind = l.props.find_group(other).unwrap().get("kind").unwrap().uid;
            let starch = effectcraft_engine::effects::puppet::PinKind::Starch.index();
            s.execute("prop.set", json!({"layer": id, "prop": kind, "value": starch})).unwrap();
        } else if case == "copy opened" {
            let copy = std::env::temp_dir().join(format!("effectcraft-puppet-recording-{}.ecproj", std::process::id()));
            s.execute("file.saveAs", json!({"path": copy.to_string_lossy()})).unwrap();
            opened = s.time();
            s.execute("file.open", json!({"path": copy.to_string_lossy()})).unwrap();
            s.set_time(opened);
            std::fs::remove_file(copy).unwrap();
            assert!(s.active_comp().unwrap().layer(LayerId(id)).unwrap().props.find_group(lead).is_some(), "the same ids");
        } else if case.ends_with("deleted") {
            let gone = if case == "other deleted" { other } else { lead };
            s.execute("puppet.removePin", json!({"layer": id, "pin": gone})).unwrap();
        }
        let end = at + vec2(45.0, 0.0);
        h.event(Event::PointerMoved(end));
        h.step();
        let missed = matches!(case, "release missed" | "missed, then pressed");
        if missed {
            let ctx = h.ctx.clone();
            effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "layer.openLayer", json!({"layer": id})).unwrap();
            h.step();
        }
        h.event(Event::PointerButton { pos: end, button: egui::PointerButton::Primary, pressed: false, modifiers });
        h.run_steps(2);
        if missed {
            h.event(Event::ModifiersChanged(egui::Modifiers::NONE));
            h.state_mut().show_panel(effectcraft_ui_egui::dock::PanelKind::Composition);
            h.run_steps(3);
            assert_ne!(h.state().session.time(), began, "the release was missed");
            let button = if case == "release missed" { egui::PointerButton::Middle } else { egui::PointerButton::Primary };
            drag_with(&mut h, button, end + vec2(0.0, 90.0), end + vec2(40.0, 110.0));
        }
        assert_eq!(h.state().session.time(), opened, "{case}: status {}", h.state().ui.status);
        if missed || matches!(case, "dragged deleted" | "copy opened") {
            assert_eq!(pin_keys(&h, id, other).1.len(), 1, "{case}: nothing recorded");
        } else {
            assert!(pin_keys(&h, id, lead).1.len() > 1, "{case}: {:?}, status {}", pin_keys(&h, id, lead), h.state().ui.status);
        }
    }
}

/// A drag of a pin ends when another project is opened under it, also one with the same ids: the pins
/// there stay where they are.
#[test]
fn a_pin_drag_does_not_go_on_in_another_project() {
    let (mut h, id, bend) = puppet_harness();
    h.state_mut().ui.tool = Tool::Puppet;
    h.run_steps(2);
    let pin = drawn_pins(&h).into_iter().find(|p| *p != bend).unwrap();
    let position = |h: &Harness<'_, EffectcraftApp>| {
        let layer = h.state().session.active_comp().unwrap().layer(LayerId(id)).unwrap();
        format!("{:?}", layer.props.find_group(pin).unwrap().get("position").unwrap())
    };
    let before = position(&h);
    let at = rect(&h, &format!("viewer.puppetPin.{pin}")).center();
    h.event(Event::PointerMoved(at));
    h.event(Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() });
    h.step();
    for i in 1..=4 {
        h.event(Event::PointerMoved(at + vec2(i as f32 * 5.0, 0.0)));
        h.step();
    }
    let copy = std::env::temp_dir().join(format!("effectcraft-puppet-drag-{}.ecproj", std::process::id()));
    let s = &mut h.state_mut().session;
    s.execute("file.saveAs", json!({"path": copy.to_string_lossy()})).unwrap();
    s.execute("file.open", json!({"path": copy.to_string_lossy()})).unwrap();
    std::fs::remove_file(copy).unwrap();
    let opened = position(&h);
    assert_ne!(opened, before, "the drag had begun");
    for i in 5..=8 {
        h.event(Event::PointerMoved(at + vec2(i as f32 * 5.0, 0.0)));
        h.step();
    }
    h.event(Event::PointerButton { pos: at + vec2(40.0, 0.0), button: egui::PointerButton::Primary, pressed: false, modifiers: Default::default() });
    h.run_steps(2);
    assert_eq!(position(&h), opened);
}

/// A drag of a pin ends when the pin is undone under it, also when a new pin with its id takes its
/// place in between: that one stays where it was put.
#[test]
fn a_pin_drag_does_not_go_on_with_a_pin_added_after_an_undo() {
    let (mut h, id, _) = puppet_harness();
    h.state_mut().ui.tool = Tool::Puppet;
    let add = |h: &mut Harness<'_, EffectcraftApp>, x: f64| {
        let added = h.state_mut().session.execute("puppet.addPin", json!({"layer": id, "position": [x, 30]})).unwrap();
        added["pin"].as_u64().unwrap()
    };
    let position = |h: &Harness<'_, EffectcraftApp>, pin: u64| {
        let layer = h.state().session.active_comp().unwrap().layer(LayerId(id)).unwrap();
        format!("{:?}", layer.props.find_group(pin).unwrap().get("position").unwrap())
    };
    let pin = add(&mut h, 30.0);
    h.run_steps(2);
    let before = position(&h, pin);
    let at = rect(&h, &format!("viewer.puppetPin.{pin}")).center();
    h.event(Event::PointerMoved(at));
    h.event(Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() });
    h.step();
    for i in 1..=4 {
        h.event(Event::PointerMoved(at + vec2(i as f32 * 5.0, 0.0)));
        h.step();
    }
    assert_ne!(position(&h, pin), before, "the drag had begun");
    assert!(h.state_mut().session.undo() && h.state_mut().session.undo());
    // The history can be too short to hold what was undone.
    h.state_mut().session.prefs.general.undo_levels = 1;
    assert_eq!(add(&mut h, 60.0), pin, "the new pin has the id of the undone one");
    let added = position(&h, pin);
    for i in 5..=8 {
        h.event(Event::PointerMoved(at + vec2(i as f32 * 5.0, 0.0)));
        h.step();
    }
    h.event(Event::PointerButton { pos: at + vec2(40.0, 0.0), button: egui::PointerButton::Primary, pressed: false, modifiers: Default::default() });
    h.run_steps(2);
    assert_eq!(position(&h, pin), added);
}

/// Edits made elsewhere during a pin drag (by a script or agent), also ones that fold into each
/// other, don't end it: only an undo does.
#[test]
fn a_pin_drag_goes_on_through_other_edits() {
    let (mut h, id, bend) = puppet_harness();
    h.state_mut().ui.tool = Tool::Puppet;
    h.run_steps(2);
    let pin = drawn_pins(&h).into_iter().find(|p| *p != bend).unwrap();
    let position = |h: &Harness<'_, EffectcraftApp>| {
        let layer = h.state().session.active_comp().unwrap().layer(LayerId(id)).unwrap();
        format!("{:?}", layer.props.find_group(pin).unwrap().get("position").unwrap())
    };
    let at = rect(&h, &format!("viewer.puppetPin.{pin}")).center();
    h.event(Event::PointerMoved(at));
    h.event(Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() });
    h.step();
    for i in 1..=4 {
        h.event(Event::PointerMoved(at + vec2(i as f32 * 5.0, 0.0)));
        h.step();
    }
    let held = position(&h);
    for opacity in [90, 80, 70] {
        let edit = json!({"layer": id, "path": "transform/opacity", "value": opacity, "merge": "script-opacity"});
        h.state_mut().session.execute("prop.set", edit).unwrap();
        h.step();
    }
    h.event(Event::PointerMoved(at + vec2(30.0, 0.0)));
    h.step();
    let held = (position(&h) != held).then(|| position(&h)).expect("the drag goes on");
    // Nor do so many that the undo levels leave no step of the drag.
    h.state_mut().session.prefs.general.undo_levels = 1;
    for opacity in [60, 50, 40] {
        h.state_mut().session.execute("prop.set", json!({"layer": id, "path": "transform/opacity", "value": opacity})).unwrap();
        h.step();
    }
    h.event(Event::PointerMoved(at + vec2(40.0, 0.0)));
    h.step();
    assert_ne!(position(&h), held, "the drag goes on");
}

/// A pin drag whose release the viewer missed keeps its undo step for itself: the next drag is
/// another one.
#[test]
fn the_pin_drag_after_a_missed_release_is_an_undo_step_of_its_own() {
    let (mut h, id, bend) = puppet_harness();
    h.state_mut().ui.tool = Tool::Puppet;
    h.run_steps(2);
    let pin = drawn_pins(&h).into_iter().find(|p| *p != bend).unwrap();
    let steps = h.state().session.history.undo.len();
    for missed in [true, false] {
        let at = rect(&h, &format!("viewer.puppetPin.{pin}")).center();
        h.event(Event::PointerMoved(at));
        h.event(Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() });
        h.step();
        for i in 1..=4 {
            h.event(Event::PointerMoved(at + vec2(i as f32 * 5.0, 0.0)));
            h.step();
        }
        if missed {
            let ctx = h.ctx.clone();
            effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "layer.openLayer", json!({"layer": id})).unwrap();
            h.step();
        }
        h.event(Event::PointerButton { pos: at + vec2(20.0, 0.0), button: egui::PointerButton::Primary, pressed: false, modifiers: Default::default() });
        h.run_steps(2);
        h.state_mut().show_panel(effectcraft_ui_egui::dock::PanelKind::Composition);
        h.run_steps(3);
    }
    assert_eq!(h.state().session.history.undo.len(), steps + 2);
}

/// With several Puppet effects a press is judged by the mesh of the one it edits. Where only
/// another effect's mesh reaches, off the art, there is nothing to pin: a drag is a marquee, as on
/// any empty part of the comp (#2865).
#[test]
fn a_drag_from_another_puppet_effects_mesh_is_a_marquee() {
    let (mut h, id, _) = puppet_harness();
    h.state_mut().ui.tool = Tool::Puppet;
    let right_pin = {
        let mut pins = drawn_pins(&h);
        pins.sort_by(|a, b| rect(&h, &format!("viewer.puppetPin.{a}")).min.x.total_cmp(&rect(&h, &format!("viewer.puppetPin.{b}")).min.x));
        pins[2]
    };
    let s = &mut h.state_mut().session;
    s.execute("effect.apply", json!({"layer": id, "effect": "ec.distort.puppet"})).unwrap();
    let fx: Vec<u64> = {
        let c = s.active_comp().unwrap();
        c.layer(LayerId(id)).unwrap().effects().unwrap().groups().filter(|g| effectcraft_engine::effects::puppet::is_puppet(g)).map(|g| g.uid).collect()
    };
    // The second effect gets its own mesh, stretched right past the Box; the first is worked on.
    s.state.selected_props = vec![(LayerId(id), fx[1])];
    s.execute("puppet.addPin", json!({"layer": id, "position": [10, 40]})).unwrap();
    let far = s.execute("puppet.addPin", json!({"layer": id, "position": [70, 40]})).unwrap()["pin"].clone();
    s.execute("puppet.movePin", json!({"layer": id, "pin": far, "position": [160, 40]})).unwrap();
    s.state.selected_props = vec![(LayerId(id), fx[0])];
    h.run_steps(5);
    let before = pin_count(&h, id);
    let stretched = rect(&h, &format!("viewer.puppetPin.{far}")).center();
    let right = rect(&h, &format!("viewer.puppetPin.{right_pin}")).center();
    let from = stretched - vec2(30.0, 5.0);
    assert!(from.x > right.x + 20.0, "off the Box: {from:?}");
    drag(&mut h, from, right + vec2(-10.0, 10.0));
    assert_eq!(pin_count(&h, id), before);
    assert_eq!(h.state().session.state.selected_props, [(LayerId(id), right_pin)], "the box selects the pin inside it");
}

/// A recording takes the selected pins from the project: one of an effect whose overlay is not
/// drawn yet is recorded with the rest. Pins that record no motion stay out of it, since the
/// engine would refuse the whole recording.
#[test]
fn a_puppet_recording_takes_every_selected_pin_of_the_layer() {
    let (mut h, id, _) = puppet_harness();
    let s = &mut h.state_mut().session;
    s.execute("effect.apply", json!({"layer": id, "effect": "ec.distort.puppet"})).unwrap();
    let c = s.active_comp().unwrap();
    let fx = c.layer(LayerId(id)).unwrap().effects().unwrap().groups().filter(|g| effectcraft_engine::effects::puppet::is_puppet(g)).last().unwrap().uid;
    s.state.selected_props = vec![(LayerId(id), fx)];
    let other = s.execute("puppet.addPin", json!({"layer": id, "position": [40, 15]})).unwrap()["pin"].as_u64().unwrap();
    let [bend, starch] =
        ["bend", "starch"].map(|kind| s.execute("puppet.addPin", json!({"layer": id, "kind": kind, "position": [20, 60]})).unwrap()["pin"].as_u64().unwrap());
    let app = h.state();
    let layer = app.session.active_comp().unwrap().layer(LayerId(id)).unwrap();
    let first = drawn_pins(&h)[0];
    let selected = [first, other, fx, bend, starch].map(|u| (LayerId(id), u)).into_iter().chain([(LayerId(id + 1000), other)]).collect::<Vec<_>>();
    assert_eq!(effectcraft_ui_egui::panels::puppet_tool::recorded_with(layer, first, &selected), [other], "pins of this layer that move, only");
    assert!(effectcraft_ui_egui::panels::puppet_tool::recorded_with(layer, first, &selected[1..]).is_empty(), "an unselected pin records alone");
}

/// A pin's Position property and its keys' times (seconds).
fn pin_keys(h: &Harness<'_, EffectcraftApp>, layer: u64, pin: u64) -> (u64, Vec<f64>) {
    let l = h.state().session.active_comp().unwrap().layer(LayerId(layer)).unwrap().clone();
    let pos = l.props.find_group(pin).unwrap().get("position").unwrap().clone();
    (pos.uid, pos.keys.iter().map(|k| k.time.seconds()).collect())
}

/// The keys the Timeline draws for a property, left to right.
fn timeline_keys(h: &Harness<'_, EffectcraftApp>, prop: u64) -> Vec<Pos2> {
    let mut ks: Vec<Pos2> =
        h.state().auto.query(&format!("timeline.key.{prop}.")).iter().map(|e| pos2(e.rect[0] + e.rect[2] / 2.0, e.rect[1] + e.rect[3] / 2.0)).collect();
    ks.sort_by(|a, b| a.x.total_cmp(&b.x));
    ks
}

/// The pin the last click placed (placing a pin selects it).
fn placed_pin(h: &Harness<'_, EffectcraftApp>) -> u64 {
    h.state().session.state.selected_props.last().map(|(_, u)| *u).unwrap()
}

/// #273: U shows each pin's keyframed Position under its pin (Puppet ▸ Mesh 1 ▸ Deform ▸ Puppet
/// Pin 1 ▸ Position) rather than as one more "Position"; a pin moved or placed in the viewer
/// afterwards shows its keys there too (they were made but not shown); and pin keys select, move
/// and delete like any others.
#[test]
fn puppet_pin_keys_show_under_their_pins_in_the_timeline() {
    let (mut h, id, bend) = puppet_harness();
    h.state_mut().ui.tool = Tool::Puppet;
    let pins: Vec<u64> = h.state().auto.previous.iter().filter_map(|e| e.id.strip_prefix("viewer.puppetPin.")?.parse().ok()).filter(|p| *p != bend).collect();
    let ctx = h.ctx.clone();
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "anim.reveal", json!({"kind": "keyframes"})).unwrap();
    h.run_steps(3);
    assert_eq!(pins.len(), 2);
    for pin in &pins {
        let row = h.state().auto.find(&format!("timeline.group.{pin}.name")).map(|e| e.label.clone()).unwrap_or_default();
        assert!(row.starts_with("Puppet Pin"), "the pin's row: {row:?}");
        assert_eq!(timeline_keys(&h, pin_keys(&h, id, *pin).0).len(), 1, "its key at 0 s");
    }
    // Moved at 1 s: keyed there, in view.
    h.state_mut().session.set_time(effectcraft_engine::time::Tick::from_seconds_f64(1.0));
    h.run_steps(2);
    let pa = rect(&h, &format!("viewer.puppetPin.{}", pins[0])).center();
    drag(&mut h, pa, pa + vec2(20.0, 10.0));
    let (pos, times) = pin_keys(&h, id, pins[0]);
    assert_eq!(times.len(), 2);
    assert_eq!(timeline_keys(&h, pos).len(), 2, "both keys drawn");
    // A pin placed after U shows with its key too.
    let at = screen(&h, [320.0, 210.0]);
    click(&mut h, at);
    let new = placed_pin(&h);
    assert!(!pins.contains(&new) && new != bend);
    assert!(h.state().auto.find(&format!("timeline.group.{new}.name")).is_some(), "the new pin's row");
    assert_eq!(timeline_keys(&h, pin_keys(&h, id, new).0).len(), 1, "and its key");
    // Click the 1 s key, drag it half a second later, delete it.
    let ks = timeline_keys(&h, pos);
    click(&mut h, ks[1]);
    assert_eq!(h.state().session.state.selected_keys.iter().map(|k| k.prop).collect::<Vec<_>>(), [pos]);
    let half = (ks[1].x - ks[0].x) / 2.0;
    drag(&mut h, ks[1], ks[1] + vec2(half, 0.0));
    let t = pin_keys(&h, id, pins[0]).1;
    assert!((t[1] - 1.5).abs() < 0.05, "moved: {t:?}");
    h.input_mut().events.push(Event::Key { key: egui::Key::Delete, physical_key: None, pressed: true, repeat: false, modifiers: Default::default() });
    h.run_steps(2);
    assert_eq!(pin_keys(&h, id, pins[0]).1, [0.0], "deleted; the pin stays");
}

/// #273: on a layer twirled open in the Timeline, placing a pin twirls open Effects ▸ Puppet ▸
/// Mesh 1 ▸ Deform ▸ the pin, so its Position key shows; a collapsed layer stays collapsed, as
/// in After Effects.
#[test]
fn placing_a_pin_opens_its_groups_on_a_twirled_open_layer() {
    let mut h = harness();
    let s = &mut h.state_mut().session;
    s.execute("edit.clear", json!({"layers": ["Plate"]})).unwrap();
    s.execute("layer.select", json!({"layers": ["Box"]})).unwrap();
    let id = s.state.selected_layers[0].0;
    h.state_mut().ui.tool = Tool::Puppet;
    h.run_steps(2);
    let at = screen(&h, [300.0, 160.0]);
    click(&mut h, at);
    assert!(h.state().ui.timeline.open_groups.is_empty() && h.state().ui.timeline.open_layers.is_empty(), "collapsed stays collapsed");
    let twirl = rect(&h, &format!("timeline.layer.{id}.twirl")).center();
    click(&mut h, twirl);
    assert!(h.state().ui.timeline.open_layers.contains(&id));
    let at = screen(&h, [340.0, 200.0]);
    click(&mut h, at);
    let pin = placed_pin(&h);
    assert_eq!(timeline_keys(&h, pin_keys(&h, id, pin).0).len(), 1, "the new pin's Position key shows");
}

/// #284: the Puppet tools stay on the layer being rigged: a pin goes on its mesh where the
/// deformation has stretched it past the layer's own bounds (over another layer), and a click on
/// another layer neither selects it nor rigs it.
#[test]
fn puppet_pins_go_on_the_deformed_mesh_and_the_tool_stays_on_the_rigged_layer() {
    let mut h = harness();
    let s = &mut h.state_mut().session;
    s.execute("layer.select", json!({"layers": ["Box"]})).unwrap();
    let (boxl, plate) = (s.state.selected_layers[0], s.active_comp().unwrap().layers[1].id);
    s.execute("puppet.addPin", json!({"layer": boxl.0, "position": [10, 40]})).unwrap();
    let right = s.execute("puppet.addPin", json!({"layer": boxl.0, "position": [70, 40]})).unwrap()["pin"].as_u64().unwrap();
    // Stretch the Box to the right: its right edge (layer x 80, comp x 360) moves well past 400.
    s.execute("puppet.movePin", json!({"layer": boxl.0, "pin": right, "position": [140, 40]})).unwrap();
    h.state_mut().ui.tool = Tool::Puppet;
    h.run_steps(3);
    let pins = |h: &mut Harness<'_, EffectcraftApp>| {
        let info = h.state_mut().session.execute("puppet.info", json!({"layer": boxl.0})).unwrap();
        info["meshes"].as_array().unwrap().iter().map(|m| m["pins"].as_array().unwrap().len()).sum::<usize>()
    };
    let rigged = |h: &Harness<'_, EffectcraftApp>, l: LayerId| {
        h.state().session.active_comp().unwrap().layer(l).unwrap().effects().is_some_and(|f| f.groups().next().is_some())
    };
    // Comp (380, 180) is layer (100, 40): past the Box's own edge, over the Plate, on the
    // stretched mesh.
    let at = screen(&h, [380.0, 180.0]);
    click(&mut h, at);
    assert_eq!(pins(&mut h), 3, "the pin went on the deformed mesh");
    assert_eq!(h.state().session.state.selected_layers, vec![boxl]);
    assert!(!rigged(&h, plate), "the Plate got no Puppet");
    // Far from the Box, on the Plate only: nothing.
    let at = screen(&h, [40.0, 40.0]);
    click(&mut h, at);
    assert_eq!(pins(&mut h), 3);
    assert_eq!(h.state().session.state.selected_layers, vec![boxl], "the tool stays on the Box");
    assert!(!rigged(&h, plate));
}

/// #2865: a press where the deformed layer is empty, though on its original bounds, adds nothing:
/// a click leaves the rig alone and a drag from there is a pin marquee.
#[test]
fn puppet_press_where_the_deformed_layer_is_empty_is_a_marquee_not_a_copy() {
    let mut h = harness();
    let s = &mut h.state_mut().session;
    s.execute("edit.clear", json!({"layers": ["Plate"]})).unwrap();
    s.execute("layer.select", json!({"layers": ["Box"]})).unwrap();
    let id = s.state.selected_layers[0].0;
    let a = s.execute("puppet.addPin", json!({"layer": id, "position": [10, 40]})).unwrap()["pin"].as_u64().unwrap();
    let b = s.execute("puppet.addPin", json!({"layer": id, "position": [70, 40]})).unwrap()["pin"].as_u64().unwrap();
    // Carry the Box 60 px right: its left part (comp x 280..340) is now empty.
    s.execute("puppet.movePin", json!({"layer": id, "pin": a, "position": [70, 40]})).unwrap();
    s.execute("puppet.movePin", json!({"layer": id, "pin": b, "position": [130, 40]})).unwrap();
    h.state_mut().ui.tool = Tool::Puppet;
    h.run_steps(3);
    let rig = |h: &mut Harness<'_, EffectcraftApp>| {
        let info = h.state_mut().session.execute("puppet.info", json!({"layer": id})).unwrap();
        let meshes = info["meshes"].as_array().unwrap().clone();
        (meshes.len(), meshes.iter().map(|m| m["pins"].as_array().unwrap().len()).sum::<usize>())
    };
    // Above the pins' row (comp y 180): a marquee whose edge runs through the pins leaves them to
    // rounding.
    let at = screen(&h, [285.0, 170.0]);
    click(&mut h, at);
    assert_eq!(rig(&mut h), (1, 2), "the click made nothing");
    let comp = rect(&h, "viewer.comp");
    drag(&mut h, at, comp.max - vec2(4.0, 4.0));
    assert_eq!(rig(&mut h), (1, 2), "nor did the drag");
    let mut sel: Vec<u64> = h.state().session.state.selected_props.iter().map(|(_, u)| *u).collect();
    sel.sort();
    assert_eq!(sel, [a, b], "the drag's marquee selected the pins");
    // On the deformed shape a click still pins it.
    let at = screen(&h, [380.0, 180.0]);
    click(&mut h, at);
    assert_eq!(rig(&mut h), (1, 3));
}

/// A Box with no Plate behind it, the given Puppet tool active: (harness, the Box's layer id).
fn puppet_tool_harness(tool: Tool) -> (Harness<'static, EffectcraftApp>, u64) {
    let mut h = harness();
    let s = &mut h.state_mut().session;
    s.execute("edit.clear", json!({"layers": ["Plate"]})).unwrap();
    s.execute("layer.select", json!({"layers": ["Box"]})).unwrap();
    let id = s.state.selected_layers[0].0;
    h.state_mut().ui.tool = tool;
    h.run_steps(2);
    (h, id)
}

/// The Box's pins (puppet.info): (kind, rest, position) each.
fn puppet_pins(h: &mut Harness<'_, EffectcraftApp>, layer: u64) -> Vec<(String, [f64; 2], [f64; 2])> {
    let info = h.state_mut().session.execute("puppet.info", json!({"layer": layer})).unwrap();
    let xy = |v: &serde_json::Value| [v[0].as_f64().unwrap_or(f64::NAN), v[1].as_f64().unwrap_or(f64::NAN)];
    info["meshes"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|m| m["pins"].as_array().unwrap().clone())
        .map(|p| (p["kind"].as_str().unwrap().to_owned(), xy(&p["rest"]), xy(&p["position"])))
        .collect()
}

#[test]
fn puppet_press_drag_on_the_art_places_and_drags_one_pin() {
    let near = |a: [f64; 2], b: [f64; 2]| (a[0] - b[0]).abs() < 1.5 && (a[1] - b[1]).abs() < 1.5;
    for (tool, kind, label) in [
        (Tool::Puppet, "position", "Add Puppet Pin"),
        (Tool::PuppetStarch, "starch", "Add Starch Pin"),
        (Tool::PuppetOverlap, "overlap", "Add Overlap Pin"),
        (Tool::PuppetBend, "bend", "Add Puppet Pin"),
    ] {
        let (mut h, id) = puppet_tool_harness(tool);
        let undo = h.state().session.history.undo.len();
        let (from, to) = (screen(&h, [300.0, 160.0]), screen(&h, [340.0, 200.0]));
        hold_drag(&mut h, from, to, Default::default());
        let pins = puppet_pins(&mut h, id);
        assert_eq!(pins.len(), 1, "{kind}: one pin, placed on the press: {pins:?}");
        let (k, rest, position) = pins[0].clone();
        assert_eq!(k, kind);
        match kind {
            "position" | "advanced" => {
                assert!(near(rest, [20.0, 20.0]), "{kind}: the pin holds the pressed point: {rest:?}");
                assert!(near(position, [60.0, 60.0]), "{kind}: and carried it to the release point: {position:?}");
            }
            "bend" => assert!(near(rest, [20.0, 20.0]), "{kind}: stays where it was placed: {rest:?}"),
            _ => assert!(near(rest, [60.0, 60.0]) && near(position, [60.0, 60.0]), "{kind}: placed at the release point: {rest:?} {position:?}"),
        }
        let pin = placed_pin(&h);
        assert_eq!(h.state().session.state.selected_props, vec![(LayerId(id), pin)], "{kind}: the new pin is selected");
        let hist = &h.state().session.history;
        assert_eq!(hist.undo.len(), undo + 1, "{kind}: placing and dragging is one undo step");
        assert_eq!(hist.undo.last().map(|(l, _)| l.as_str()), Some(label));
        h.state_mut().session.execute("edit.undo", json!({})).unwrap();
        assert!(puppet_pins(&mut h, id).is_empty(), "{kind}: undo removes the pin");
    }
}

#[test]
fn puppet_click_adds_a_pin_at_the_click_and_the_next_drag_is_its_own_step() {
    let near = |a: [f64; 2], b: [f64; 2]| (a[0] - b[0]).abs() < 1.5 && (a[1] - b[1]).abs() < 1.5;
    let (mut h, id) = puppet_tool_harness(Tool::Puppet);
    let undo = h.state().session.history.undo.len();
    let at = screen(&h, [300.0, 160.0]);
    click(&mut h, at);
    let pins = puppet_pins(&mut h, id);
    assert_eq!(pins.len(), 1, "{pins:?}");
    assert!(near(pins[0].1, [20.0, 20.0]) && near(pins[0].2, [20.0, 20.0]), "at the click, nothing moved: {pins:?}");
    assert_eq!(h.state().session.history.undo.len(), undo + 1);
    let (from, to) = (screen(&h, [350.0, 200.0]), screen(&h, [330.0, 180.0]));
    hold_drag(&mut h, from, to, Default::default());
    let pins = puppet_pins(&mut h, id);
    assert_eq!(pins.len(), 2, "{pins:?}");
    assert!(near(pins[0].2, [20.0, 20.0]), "the first pin stays: {pins:?}");
    assert!(near(pins[1].1, [70.0, 60.0]) && near(pins[1].2, [50.0, 40.0]), "the second followed the drag: {pins:?}");
    h.state_mut().session.execute("edit.undo", json!({})).unwrap();
    assert_eq!(puppet_pins(&mut h, id).len(), 1, "undo takes back the drag's pin only");
}

#[test]
fn puppet_starch_drag_on_a_deformed_mesh_rests_where_a_click_would() {
    let near = |a: [f64; 2], b: [f64; 2], tol: f64| (a[0] - b[0]).abs() < tol && (a[1] - b[1]).abs() < tol;
    let tool = Tool::PuppetStarch;
    let (mut h, id) = puppet_tool_harness(tool);
    let s = &mut h.state_mut().session;
    s.execute("puppet.addPin", json!({"layer": id, "position": [10, 40]})).unwrap();
    let b = s.execute("puppet.addPin", json!({"layer": id, "position": [70, 40]})).unwrap()["pin"].as_u64().unwrap();
    s.execute("puppet.movePin", json!({"layer": id, "pin": b, "position": [130, 40]})).unwrap();
    h.run_steps(3);
    let rest_of_new = |h: &mut Harness<'_, EffectcraftApp>| {
        let pins = puppet_pins(h, id);
        assert_eq!(pins.len(), 3, "{tool:?}: one new pin: {pins:?}");
        pins[2].1
    };
    let release = screen(&h, [380.0, 180.0]);
    click(&mut h, release);
    let clicked = rest_of_new(&mut h);
    h.state_mut().session.execute("edit.undo", json!({})).unwrap();
    h.run_steps(2);
    let press = screen(&h, [360.0, 180.0]);
    hold_drag(&mut h, press, release, Default::default());
    let dragged = rest_of_new(&mut h);
    assert!(near(dragged, clicked, 0.25), "{tool:?}: the drag rests where the click does: {dragged:?} vs {clicked:?}");
    assert!(!near(dragged, [100.0, 40.0], 1.5), "{tool:?}: not at the deformed release point: {dragged:?}");
}

#[test]
fn puppet_starch_drag_onto_another_mesh_places_the_pin_on_that_mesh() {
    let near = |a: [f64; 2], b: [f64; 2]| (a[0] - b[0]).abs() < 1.5 && (a[1] - b[1]).abs() < 1.5;
    for (tool, kind) in [(Tool::PuppetStarch, "starch")] {
        let (mut h, id) = puppet_tool_harness(tool);
        let s = &mut h.state_mut().session;
        for x in [[0, 25], [55, 80]] {
            s.execute("mask.new", json!({"layer": id, "vertices": [[x[0], 0], [x[1], 0], [x[1], 80], [x[0], 80]], "closed": true})).unwrap();
        }
        s.execute("puppet.addPin", json!({"layer": id, "position": [12, 40]})).unwrap();
        s.execute("puppet.addPin", json!({"layer": id, "position": [68, 40]})).unwrap();
        h.run_steps(3);
        let undo = h.state().session.history.undo.len();
        let (from, to) = (screen(&h, [292.0, 155.0]), screen(&h, [348.0, 205.0]));
        hold_drag(&mut h, from, to, Default::default());
        let info = h.state_mut().session.execute("puppet.info", json!({"layer": id})).unwrap();
        let pins = |m: usize| info["meshes"][m]["pins"].as_array().unwrap().clone();
        let kinds = |m: usize| pins(m).iter().map(|p| p["kind"].as_str().unwrap().to_owned()).collect::<Vec<_>>();
        assert_eq!(kinds(0), ["position"], "{kind}: nothing added to the pressed piece's mesh");
        assert_eq!(kinds(1), ["position", kind], "{kind}: the pin is on the released-on piece's mesh");
        let rest = &pins(1)[1]["rest"];
        let rest = [rest[0].as_f64().unwrap(), rest[1].as_f64().unwrap()];
        assert!(near(rest, [68.0, 65.0]), "{kind}: at the release point: {rest:?}");
        assert_eq!(h.state().session.history.undo.len(), undo + 1, "{kind}: one undo step");
        h.state_mut().session.execute("edit.undo", json!({})).unwrap();
        assert_eq!(puppet_pins(&mut h, id).len(), 2, "{kind}: undo takes the whole gesture back");
    }
}

#[test]
fn puppet_starch_drag_onto_unmeshed_art_meshes_it() {
    let near = |a: [f64; 2], b: [f64; 2]| (a[0] - b[0]).abs() < 1.5 && (a[1] - b[1]).abs() < 1.5;
    for (tool, kind) in [(Tool::PuppetStarch, "starch")] {
        let (mut h, id) = puppet_tool_harness(tool);
        let s = &mut h.state_mut().session;
        for x in [[0, 25], [55, 80]] {
            s.execute("mask.new", json!({"layer": id, "vertices": [[x[0], 0], [x[1], 0], [x[1], 80], [x[0], 80]], "closed": true})).unwrap();
        }
        s.execute("puppet.addPin", json!({"layer": id, "position": [12, 40]})).unwrap();
        h.run_steps(3);
        let undo = h.state().session.history.undo.len();
        let (from, to) = (screen(&h, [292.0, 155.0]), screen(&h, [348.0, 205.0]));
        hold_drag(&mut h, from, to, Default::default());
        let info = h.state_mut().session.execute("puppet.info", json!({"layer": id})).unwrap();
        let meshes = info["meshes"].as_array().unwrap().clone();
        assert_eq!(meshes.len(), 2, "{kind}: the released-on piece gets a mesh: {info}");
        let kinds = |m: usize| meshes[m]["pins"].as_array().unwrap().iter().map(|p| p["kind"].as_str().unwrap().to_owned()).collect::<Vec<_>>();
        assert_eq!(kinds(0), ["position"], "{kind}: nothing added to the pressed piece's mesh");
        assert_eq!(kinds(1), [kind], "{kind}: the pin is on the new mesh");
        let rest = &meshes[1]["pins"][0]["rest"];
        let rest = [rest[0].as_f64().unwrap(), rest[1].as_f64().unwrap()];
        assert!(near(rest, [68.0, 65.0]), "{kind}: at the release point: {rest:?}");
        assert_eq!(h.state().session.history.undo.len(), undo + 1, "{kind}: one undo step");
        h.state_mut().session.execute("edit.undo", json!({})).unwrap();
        let info = h.state_mut().session.execute("puppet.info", json!({"layer": id})).unwrap();
        assert_eq!(info["meshes"].as_array().unwrap().len(), 1, "{kind}: undo takes the new mesh back");
        assert_eq!(puppet_pins(&mut h, id).len(), 1, "{kind}: and the pin");
    }
}

#[test]
fn puppet_starch_drag_released_off_the_art_adds_no_mesh() {
    for (tool, kind) in [(Tool::PuppetStarch, "starch")] {
        let (mut h, id) = puppet_tool_harness(tool);
        let s = &mut h.state_mut().session;
        for x in [[0, 25], [55, 80]] {
            s.execute("mask.new", json!({"layer": id, "vertices": [[x[0], 0], [x[1], 0], [x[1], 80], [x[0], 80]], "closed": true})).unwrap();
        }
        s.execute("puppet.addPin", json!({"layer": id, "position": [12, 40]})).unwrap();
        h.run_steps(3);
        let undo = h.state().session.history.undo.len();
        let (from, to) = (screen(&h, [292.0, 155.0]), screen(&h, [410.0, 180.0]));
        hold_drag(&mut h, from, to, Default::default());
        let info = h.state_mut().session.execute("puppet.info", json!({"layer": id})).unwrap();
        let meshes = info["meshes"].as_array().unwrap().clone();
        assert_eq!(meshes.len(), 1, "{kind}: a release off the art makes no mesh: {info}");
        let kinds: Vec<String> = meshes[0]["pins"].as_array().unwrap().iter().map(|p| p["kind"].as_str().unwrap().to_owned()).collect();
        assert_eq!(kinds, ["position", kind], "{kind}: the pin stays on the pressed piece's mesh");
        assert_eq!(h.state().session.history.undo.len(), undo + 1, "{kind}: one undo step");
    }
}

#[test]
fn puppet_starch_drag_off_unmeshed_art_leaves_no_mesh_behind() {
    for (right_meshed, left_empty_mesh) in [(true, false), (false, false), (true, true)] {
        for (tool, kind) in [(Tool::PuppetStarch, "starch")] {
            let case = format!("{kind}, right meshed {right_meshed}, empty left mesh {left_empty_mesh}");
            let (mut h, id) = puppet_tool_harness(tool);
            let s = &mut h.state_mut().session;
            for x in [[0, 25], [55, 80]] {
                s.execute("mask.new", json!({"layer": id, "vertices": [[x[0], 0], [x[1], 0], [x[1], 80], [x[0], 80]], "closed": true})).unwrap();
            }
            if left_empty_mesh {
                let pin = s.execute("puppet.addPin", json!({"layer": id, "position": [12, 40]})).unwrap()["pin"].as_u64().unwrap();
                s.execute("puppet.removePin", json!({"layer": id, "pins": [pin]})).unwrap();
            }
            if right_meshed {
                s.execute("puppet.addPin", json!({"layer": id, "position": [68, 40]})).unwrap();
            }
            h.run_steps(3);
            let meshes_before = if left_empty_mesh { 2 } else { 1 };
            let undo = h.state().session.history.undo.len();
            let (from, to) = (screen(&h, [292.0, 155.0]), screen(&h, [348.0, 205.0]));
            hold_drag(&mut h, from, to, Default::default());
            let info = h.state_mut().session.execute("puppet.info", json!({"layer": id})).unwrap();
            let meshes = info["meshes"].as_array().unwrap().clone();
            assert_eq!(meshes.len(), meshes_before, "{case}: no mesh left behind on the pressed piece: {info}");
            let kinds = |m: &serde_json::Value| m["pins"].as_array().unwrap().iter().map(|p| p["kind"].as_str().unwrap().to_owned()).collect::<Vec<_>>();
            let want: Vec<&str> = if right_meshed { vec!["position", kind] } else { vec![kind] };
            assert_eq!(kinds(meshes.last().unwrap()), want, "{case}: the pin is on the released-on piece's mesh");
            if left_empty_mesh {
                assert!(kinds(&meshes[0]).is_empty(), "{case}: the earlier mesh stays, as it was: {info}");
            }
            assert_eq!(h.state().session.history.undo.len(), undo + 1, "{case}: one undo step");
            h.state_mut().session.execute("edit.undo", json!({})).unwrap();
            let info = h.state_mut().session.execute("puppet.info", json!({"layer": id})).unwrap();
            let after = info["meshes"].as_array().unwrap().len();
            assert_eq!(after, usize::from(right_meshed) + usize::from(left_empty_mesh), "{case}: undo takes the whole gesture back: {info}");
        }
    }
}

/// Filled circles painted this frame (flattening nested shape lists).
fn circles(h: &Harness<'_, EffectcraftApp>) -> Vec<egui::epaint::CircleShape> {
    fn walk(s: &egui::Shape, out: &mut Vec<egui::epaint::CircleShape>) {
        match s {
            egui::Shape::Circle(c) => out.push(*c),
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

/// Issue #96: a selected puppet pin is filled with its colour and ringed; an unselected one is
/// hollow (dark centre, coloured outline), like selected and unselected mask vertices. They used to
/// differ by 1 px and a slight brightness change.
#[test]
fn selected_puppet_pins_are_filled_and_unselected_hollow() {
    let (mut h, _id, bend) = puppet_harness();
    let pins: Vec<u64> = h.state().auto.previous.iter().filter_map(|e| e.id.strip_prefix("viewer.puppetPin.").and_then(|r| r.parse().ok())).collect();
    let position: Vec<u64> = pins.into_iter().filter(|p| *p != bend).collect();
    let (a, b) = (position[0], position[1]);
    let pa = rect(&h, &format!("viewer.puppetPin.{a}")).center();
    let pb = rect(&h, &format!("viewer.puppetPin.{b}")).center();
    click(&mut h, pa);
    assert_eq!(h.state().session.state.selected_props.iter().map(|(_, u)| *u).collect::<Vec<_>>(), vec![a]);
    // Pointer away from the pins (hover enlarges a pin), then look at the painted pins.
    h.input_mut().events.push(Event::PointerMoved(pos2(5.0, 5.0)));
    h.run_steps(2);
    let col = effectcraft_ui_egui::panels::puppet_tool::pin_color(effectcraft_engine::effects::puppet::PinKind::Position);
    let at = |p: Pos2| circles(&h).into_iter().filter(move |c| c.center.distance(p) < 0.5).collect::<Vec<_>>();
    let dark = |c: egui::Color32| c.r().max(c.g()).max(c.b()) < 0x60;
    let sel = at(pa);
    assert!(sel.iter().any(|c| c.fill == col), "the selected pin is filled with its colour: {sel:?}");
    assert!(sel.iter().any(|c| c.fill == egui::Color32::TRANSPARENT && c.stroke.color == egui::Color32::WHITE), "and ringed in white: {sel:?}");
    let unsel = at(pb);
    assert!(!unsel.is_empty(), "the unselected pin is drawn");
    assert!(unsel.iter().all(|c| c.fill == egui::Color32::TRANSPARENT || dark(c.fill)), "the unselected pin is hollow: {unsel:?}");
    assert!(unsel.iter().any(|c| c.stroke.color == col), "with a coloured outline: {unsel:?}");
}

#[test]
fn puppet_alt_drag_over_the_art_selects_only_the_pin_inside() {
    let (mut h, _id, bend) = puppet_harness();
    let p1 = rect(&h, &format!("viewer.puppetPin.{bend}")).center();
    h.input_mut().events.push(Event::PointerMoved(p1 - vec2(6.0, 6.0)));
    h.input_mut().events.push(Event::PointerButton {
        pos: p1 - vec2(6.0, 6.0),
        button: egui::PointerButton::Primary,
        pressed: true,
        modifiers: egui::Modifiers::ALT,
    });
    h.step();
    for i in 1..=6 {
        h.input_mut().events.push(Event::PointerMoved(p1 - vec2(6.0, 6.0) + vec2(12.0, 12.0) * (i as f32 / 6.0)));
        h.step();
    }
    h.input_mut().events.push(Event::PointerButton {
        pos: p1 + vec2(6.0, 6.0),
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: egui::Modifiers::ALT,
    });
    h.run_steps(2);
    let sel: Vec<u64> = h.state().session.state.selected_props.iter().map(|(_, u)| *u).collect();
    assert_eq!(sel, vec![bend]);
}

/// Drag with `button` from `from` to `to` in steps, then release.
fn drag_with(h: &mut Harness<'_, EffectcraftApp>, button: egui::PointerButton, from: Pos2, to: Pos2) {
    h.input_mut().events.push(Event::PointerMoved(from));
    h.input_mut().events.push(Event::PointerButton { pos: from, button, pressed: true, modifiers: Default::default() });
    h.step();
    for i in 1..=8 {
        h.input_mut().events.push(Event::PointerMoved(from + (to - from) * (i as f32 / 8.0)));
        h.step();
    }
    h.input_mut().events.push(Event::PointerButton { pos: to, button, pressed: false, modifiers: Default::default() });
    h.run_steps(3);
}

#[test]
fn hand_drag_pans_the_viewer_and_the_pan_stays_after_release() {
    let mut h = harness();
    let before = h.state().ui.viewer.pan;
    h.state_mut().ui.tool = Tool::Hand;
    h.run_steps(2);
    let c = rect(&h, "viewer.comp").center();
    drag_with(&mut h, egui::PointerButton::Primary, c, c - vec2(50.0, 30.0));
    let end = h.state().ui.viewer.pan;
    assert!((end[0] - before[0] + 50.0).abs() < 1.0 && (end[1] - before[1] + 30.0).abs() < 1.0, "{before:?} → {end:?}");
}

/// #2854: a middle-drag over a layer pans the view and leaves the layer alone, selected or not,
/// with any tool, and adds no undo step.
#[test]
fn middle_drag_over_a_layer_pans_and_leaves_the_layer_where_it_is() {
    let mut h = harness();
    let id = layer_named(&h, "Box");
    let c = rect(&h, "viewer.comp").center();
    for (select, tool) in [(false, Tool::Selection), (true, Tool::Selection), (true, Tool::Rotate), (true, Tool::Type)] {
        let selection = if select { json!({"layers": [id.0]}) } else { json!({"layers": []}) };
        h.state_mut().session.execute("layer.select", selection).unwrap();
        h.state_mut().ui.tool = tool;
        h.state_mut().ui.viewer.pan = [0.0, 0.0];
        h.run_steps(2);
        let (p0, steps) = (position_of(&h, id), h.state().session.history.undo.len());
        drag_with(&mut h, egui::PointerButton::Middle, c, c + vec2(120.0, 60.0));
        let pan = h.state().ui.viewer.pan;
        assert!((pan[0] - 120.0).abs() < 1.0 && (pan[1] - 60.0).abs() < 1.0, "{select} {tool:?}: {pan:?}");
        assert_eq!(position_of(&h, id), p0, "{select} {tool:?}: the layer stays");
        assert_eq!(h.state().session.history.undo.len(), steps, "{select} {tool:?}: no undo step");
    }
}

/// #2854: a left drag whose release the viewer never saw (the panel wasn't drawn on that frame)
/// leaves its move gesture stored. A middle press must not run it.
#[test]
fn middle_drag_does_not_run_a_gesture_left_over_from_a_missed_release() {
    let mut h = harness();
    let id = layer_named(&h, "Box");
    h.state_mut().session.execute("layer.select", json!({"layers": [id.0]})).unwrap();
    h.run_steps(2);
    let c = rect(&h, "viewer.comp").center();
    let p = egui::PointerButton::Primary;
    h.input_mut().events.push(Event::PointerMoved(c));
    h.input_mut().events.push(Event::PointerButton { pos: c, button: p, pressed: true, modifiers: Default::default() });
    h.step();
    for i in 1..=4 {
        h.input_mut().events.push(Event::PointerMoved(c + vec2(10.0 * i as f32, 0.0)));
        h.step();
    }
    let ctx = h.ctx.clone();
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "layer.openLayer", json!({"layer": id.0})).unwrap();
    h.step();
    h.input_mut().events.push(Event::PointerButton { pos: c + vec2(40.0, 0.0), button: p, pressed: false, modifiers: Default::default() });
    h.run_steps(2);
    h.state_mut().show_panel(effectcraft_ui_egui::dock::PanelKind::Composition);
    h.run_steps(3);
    let c = rect(&h, "viewer.comp").center();
    let p0 = position_of(&h, id);
    drag_with(&mut h, egui::PointerButton::Middle, c, c + vec2(120.0, 60.0));
    assert_eq!(position_of(&h, id), p0, "the stored move didn't run");
}

fn layer_named(h: &Harness<'_, EffectcraftApp>, name: &str) -> LayerId {
    h.state().session.active_comp().unwrap().layers.iter().find(|l| l.name == name).unwrap().id
}

fn position_of(h: &Harness<'_, EffectcraftApp>, id: LayerId) -> [f64; 3] {
    h.state().session.active_comp().unwrap().layer(id).unwrap().props.prop("transform/position").unwrap().value.as_vec3()
}

/// A Spacebar press or release (`repeat`: the keyboard's auto-repeat while it is held).
fn space(h: &mut Harness<'_, EffectcraftApp>, pressed: bool, repeat: bool) {
    h.input_mut().events.push(Event::Key { key: egui::Key::Space, physical_key: None, pressed, repeat, modifiers: Default::default() });
    h.step();
}

/// #227: a Spacebar tap starts and stops the preview when it is released; held, Spacebar is the
/// Hand tool, so a drag pans the viewer and neither starts nor stops the preview. Auto-repeat
/// while it is held toggles nothing more, and a space typed in a text field doesn't preview.
#[test]
fn spacebar_taps_preview_and_held_spacebar_pans_the_viewer() {
    let mut h = harness();
    let playing = |h: &Harness<'_, EffectcraftApp>| h.state().playback.playing;
    let tap = |h: &mut Harness<'_, EffectcraftApp>| {
        space(h, true, false);
        space(h, false, false);
    };
    space(&mut h, true, false);
    assert!(!playing(&h), "the press alone doesn't play");
    space(&mut h, false, false);
    assert!(playing(&h), "the release does");
    tap(&mut h);
    assert!(!playing(&h), "another tap stops");
    // Held with auto-repeat: one toggle, on the release.
    space(&mut h, true, false);
    for _ in 0..5 {
        space(&mut h, true, true);
    }
    assert!(!playing(&h));
    space(&mut h, false, false);
    assert!(playing(&h));
    tap(&mut h);

    // Held and dragged: pans the viewer (the Box under the pointer stays), and plays nothing.
    let box_pos = |h: &Harness<'_, EffectcraftApp>| h.state().session.active_comp().unwrap().layers[0].props.prop("transform/position").unwrap().value.clone();
    let (pos, before) = (box_pos(&h), h.state().ui.viewer.pan);
    let c = rect(&h, "viewer.comp").center();
    space(&mut h, true, false);
    drag_with(&mut h, egui::PointerButton::Primary, c, c + vec2(80.0, 40.0));
    space(&mut h, false, false);
    let after = h.state().ui.viewer.pan;
    assert!((after[0] - before[0] - 80.0).abs() < 1.0 && (after[1] - before[1] - 40.0).abs() < 1.0, "{before:?} → {after:?}");
    assert_eq!(box_pos(&h), pos);
    assert!(!playing(&h), "a Spacebar drag doesn't start the preview");
    // Nor stop one.
    tap(&mut h);
    let c = rect(&h, "viewer.comp").center();
    space(&mut h, true, false);
    drag_with(&mut h, egui::PointerButton::Primary, c, c - vec2(30.0, 0.0));
    space(&mut h, false, false);
    assert!(playing(&h), "a Spacebar drag doesn't stop the preview");
    tap(&mut h);
    assert!(!playing(&h));

    // In a text field Spacebar types.
    let search = rect(&h, "timeline.search").center();
    click(&mut h, search);
    tap(&mut h);
    assert!(!playing(&h), "a space typed in the Timeline search doesn't preview");
}

#[test]
fn timeline_rows_drag_to_reorder_layers() {
    let mut h = harness();
    let names = |h: &Harness<'_, EffectcraftApp>| h.state().session.active_comp().unwrap().layers.iter().map(|l| l.name.clone()).collect::<Vec<_>>();
    assert_eq!(names(&h), ["Box", "Plate"]);
    let row = |h: &Harness<'_, EffectcraftApp>, name: &str| {
        let l = h.state().session.active_comp().unwrap().layers.iter().find(|l| l.name == name).unwrap().id.0;
        rect(h, &format!("timeline.layer.{l}.row"))
    };
    // Drag "Box" (top) below "Plate": it becomes the bottom layer, in one undo step.
    let (from, plate) = (row(&h, "Box").center(), row(&h, "Plate"));
    let steps = h.state().session.history.undo.len();
    drag(&mut h, from, plate.center() + vec2(0.0, plate.height() * 0.4));
    assert_eq!(names(&h), ["Plate", "Box"]);
    assert_eq!(h.state().session.history.undo.len(), steps + 1);
    // Dropping a layer where it already is changes nothing.
    let b = row(&h, "Box").center();
    drag(&mut h, b, b + vec2(20.0, 0.0));
    assert_eq!(names(&h), ["Plate", "Box"]);
    assert_eq!(h.state().session.history.undo.len(), steps + 1);
    // And back to the top.
    let (from, top) = (row(&h, "Box").center(), row(&h, "Plate"));
    drag(&mut h, from, top.center() - vec2(0.0, top.height() * 0.4));
    assert_eq!(names(&h), ["Box", "Plate"]);
}

fn timeline_layer_order(h: &Harness<'_, EffectcraftApp>) -> Vec<u64> {
    h.state().session.active_comp().unwrap().layers.iter().map(|l| l.id.0).collect()
}

fn timeline_layer_row(h: &Harness<'_, EffectcraftApp>, layer: u64) -> Rect {
    rect(h, &format!("timeline.layer.{layer}.row"))
}

fn start_timeline_row_drag(h: &mut Harness<'_, EffectcraftApp>, from: Pos2) {
    h.input_mut().events.push(Event::PointerMoved(from));
    h.input_mut().events.push(Event::PointerButton { pos: from, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() });
    h.step();
    h.input_mut().events.push(Event::PointerMoved(from + vec2(20.0, 0.0)));
    h.step();
    assert_eq!(h.output().platform_output.cursor_icon, egui::CursorIcon::Grabbing, "the row drag started");
}

fn release_timeline_row_drag(h: &mut Harness<'_, EffectcraftApp>, at: Pos2) {
    h.input_mut().events.push(Event::PointerMoved(at));
    h.step();
    h.input_mut().events.push(Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed: false, modifiers: Default::default() });
    h.run_steps(2);
}

fn scroll_timeline(h: &mut Harness<'_, EffectcraftApp>, dy: f32) {
    let at = rect(h, "timeline.layerMarquee").center();
    h.input_mut().events.push(Event::PointerMoved(at));
    h.input_mut().events.push(Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta: vec2(0.0, dy),
        modifiers: Default::default(),
        phase: egui::TouchPhase::Move,
        source: egui::MouseWheelSource::Wheel,
    });
    h.run_steps(20);
}

/// Wheel-scroll far enough to stop drawing the row that owns the held drag, then drop at
/// the other end of the stack. The release must work without that row's Response (#2492).
fn timeline_reorder_after_scroll(down: bool, multiple: bool) {
    let mut h = harness();
    for i in 0..38 {
        h.state_mut().session.execute("layer.newSolid", json!({"name": format!("Layer {i}"), "color": "#406080", "width": 80, "height": 80})).unwrap();
    }
    h.state_mut().session.execute("edit.deselectAll", json!({})).unwrap();
    h.run_steps(3);
    let before = timeline_layer_order(&h);
    let count = if multiple { 2 } else { 1 };
    let moving = if down { before[..count].to_vec() } else { before[before.len() - count..].to_vec() };
    if multiple {
        h.state_mut().session.execute("layer.select", json!({"layers": moving})).unwrap();
        h.run_steps(2);
    }
    if !down {
        scroll_timeline(&mut h, -10_000.0);
    }
    let origin = if down { before[0] } else { *before.last().unwrap() };
    let from = timeline_layer_row(&h, origin).center();
    // Setup fills the bounded Undo history; reserve room to count this gesture's steps.
    h.state_mut().session.history.clear();
    let steps = h.state().session.history.undo.len();
    start_timeline_row_drag(&mut h, from);
    scroll_timeline(&mut h, if down { -10_000.0 } else { 10_000.0 });
    assert!(h.state().auto.find(&format!("timeline.layer.{origin}.row")).is_none(), "the origin row was culled");
    assert_eq!(h.output().platform_output.cursor_icon, egui::CursorIcon::Grabbing, "scrolling keeps the held drag active");
    let target = if down { *before.last().unwrap() } else { before[0] };
    let row = timeline_layer_row(&h, target);
    let to = row.center() + vec2(0.0, row.height() * if down { 0.4 } else { -0.4 });
    release_timeline_row_drag(&mut h, to);

    let mut expected: Vec<u64> = before.iter().copied().filter(|id| !moving.contains(id)).collect();
    let at = if down { expected.len() } else { 0 };
    expected.splice(at..at, moving);
    assert_eq!(timeline_layer_order(&h), expected, "the offscreen origin still completes its drop");
    assert_eq!(h.state().session.history.undo.len(), steps + 1, "one reorder, including a selected group, is one undo step");
    assert_ne!(h.output().platform_output.cursor_icon, egui::CursorIcon::Grabbing, "release clears the drag feedback");
    h.state_mut().session.execute("edit.undo", json!({})).unwrap();
    assert_eq!(timeline_layer_order(&h), before);
    h.state_mut().session.execute("edit.redo", json!({})).unwrap();
    assert_eq!(timeline_layer_order(&h), expected);
    h.state_mut().session.execute("edit.deselectAll", json!({})).unwrap();
    h.run_steps(3);

    // A later, independent drag must not reuse the old gesture or selected group.
    let i = if down { expected.len() - 1 } else { 0 };
    let j = if down { i - 1 } else { 1 };
    let from = timeline_layer_row(&h, expected[i]).center();
    let row = timeline_layer_row(&h, expected[j]);
    drag(&mut h, from, row.center() + vec2(0.0, row.height() * if down { -0.4 } else { 0.4 }));
    expected.swap(i, j);
    assert_eq!(timeline_layer_order(&h), expected, "the next drag is independent");
    assert_eq!(h.state().session.history.undo.len(), steps + 2);
}

#[test]
fn timeline_rows_drag_to_bottom_after_scrolling() {
    timeline_reorder_after_scroll(true, false);
}

#[test]
fn timeline_rows_drag_to_top_after_scrolling() {
    timeline_reorder_after_scroll(false, false);
}

/// An intermediate scroll must not turn the viewport's lower edge into the stack's end.
fn timeline_reorder_at_viewport_edge(below: bool, multiple: bool) {
    let mut h = harness();
    for i in 0..38 {
        h.state_mut().session.execute("layer.newSolid", json!({"name": format!("Layer {i}"), "color": "#406080", "width": 80, "height": 80})).unwrap();
    }
    h.state_mut().session.execute("edit.deselectAll", json!({})).unwrap();
    h.run_steps(3);
    let before = timeline_layer_order(&h);
    let moving = before[..if multiple { 2 } else { 1 }].to_vec();
    h.state_mut().session.execute("layer.select", json!({"layers": moving})).unwrap();
    h.run_steps(2);
    h.state_mut().session.history.clear();
    let from = timeline_layer_row(&h, moving[0]).center();
    start_timeline_row_drag(&mut h, from);
    scroll_timeline(&mut h, -200.0);
    let visible = |h: &Harness<'_, EffectcraftApp>| {
        before.iter().copied().filter(|id| h.state().auto.find(&format!("timeline.layer.{id}.row")).is_some()).collect::<Vec<_>>()
    };
    // Leave space inside the viewport below the last rendered layer's midpoint.
    for _ in 0..20 {
        let last = timeline_layer_row(&h, *visible(&h).last().unwrap());
        if last.center().y < rect(&h, "timeline.layerMarquee").max.y - 3.0 {
            break;
        }
        scroll_timeline(&mut h, -10.0);
    }
    let shown = visible(&h);
    assert!(!shown.contains(&moving[0]), "the drag owner is culled");
    let last = *shown.last().unwrap();
    assert_ne!(last, *before.last().unwrap(), "layers remain below the viewport");
    let row = timeline_layer_row(&h, last);
    let viewport = rect(&h, "timeline.layerMarquee");
    let y = if below { (row.center().y + row.height() * 0.4).min(viewport.max.y - 1.0) } else { row.min.y + row.height() * 0.2 };
    let to = pos2(row.center().x, y);
    assert!(viewport.contains(to));
    assert_eq!(to.y > row.center().y, below);
    let mut expected: Vec<u64> = before.iter().copied().filter(|id| !moving.contains(id)).collect();
    let at = expected.iter().position(|id| *id == last).unwrap() + usize::from(below);
    expected.splice(at..at, moving);
    release_timeline_row_drag(&mut h, to);
    assert_eq!(timeline_layer_order(&h), expected, "the drop follows the indicated row boundary");
    assert_eq!(h.state().session.history.undo.len(), 1);
    assert_ne!(h.output().platform_output.cursor_icon, egui::CursorIcon::Grabbing);
    h.state_mut().session.execute("edit.undo", json!({})).unwrap();
    assert_eq!(timeline_layer_order(&h), before);
    h.state_mut().session.execute("edit.redo", json!({})).unwrap();
    assert_eq!(timeline_layer_order(&h), expected);
}

#[test]
fn timeline_rows_drag_after_last_visible_row() {
    for multiple in [false, true] {
        timeline_reorder_at_viewport_edge(true, multiple);
    }
}

#[test]
fn timeline_rows_drag_before_last_visible_row() {
    timeline_reorder_at_viewport_edge(false, false);
}

/// A removed ID must not be reinterpreted as a one-based index by layer.arrange.
fn timeline_reorder_after_deletion(delete_owner: bool) {
    let mut h = harness();
    for i in 0..6 {
        h.state_mut().session.execute("layer.newSolid", json!({"name": format!("Layer {i}"), "color": "#406080", "width": 80, "height": 80})).unwrap();
    }
    let before = timeline_layer_order(&h);
    let removed = *before.last().unwrap();
    assert!(removed > 0 && removed < before.len() as u64, "the missing ID would also resolve as a surviving layer index");
    let owner = if delete_owner { removed } else { before[0] };
    let moving = if delete_owner { vec![removed] } else { vec![owner, removed] };
    h.state_mut().session.execute("layer.select", json!({"layers": moving})).unwrap();
    h.run_steps(3);
    h.state_mut().session.history.clear();
    let from = timeline_layer_row(&h, owner).center();
    start_timeline_row_drag(&mut h, from);
    if !delete_owner {
        // Changing the selection does not change the group captured by the held drag.
        h.state_mut().session.execute("layer.select", json!({"layers": [removed]})).unwrap();
        h.run_steps(2);
    }
    key(&mut h, egui::Key::Delete, Default::default());
    assert!(h.ctx.input(|i| i.pointer.primary_down()), "Delete happened during the held drag");
    let survivors: Vec<u64> = before.iter().copied().filter(|id| *id != removed).collect();
    assert_eq!(timeline_layer_order(&h), survivors, "Delete removed only the selected layer");
    let steps = h.state().session.history.undo.len();
    let row = timeline_layer_row(&h, survivors[0]);
    release_timeline_row_drag(&mut h, row.center() - vec2(0.0, row.height() * 0.4));
    assert_eq!(timeline_layer_order(&h), survivors, "a stale drag cannot move any surviving layer");
    assert_eq!(h.state().session.history.undo.len(), steps, "release adds no undo step");
    assert_ne!(h.output().platform_output.cursor_icon, egui::CursorIcon::Grabbing);
    let from = timeline_layer_row(&h, survivors[0]).center();
    let row = timeline_layer_row(&h, survivors[1]);
    drag(&mut h, from, row.center() + vec2(0.0, row.height() * 0.4));
    let mut expected = survivors;
    expected.swap(0, 1);
    assert_eq!(timeline_layer_order(&h), expected, "a later independent drag still works");
    assert_eq!(h.state().session.history.undo.len(), steps + 1);
}

#[test]
fn timeline_rows_drag_cancels_when_the_owner_is_deleted() {
    timeline_reorder_after_deletion(true);
}

#[test]
fn timeline_rows_drag_cancels_when_a_group_member_is_deleted() {
    timeline_reorder_after_deletion(false);
}

#[test]
fn timeline_rows_drag_cancels_without_a_primary_release() {
    for escape in [false, true] {
        let mut h = harness();
        let before = timeline_layer_order(&h);
        let from = timeline_layer_row(&h, before[0]).center();
        let row = timeline_layer_row(&h, before[1]);
        let to = row.center() + vec2(0.0, row.height() * 0.4);
        let steps = h.state().session.history.undo.len();
        start_timeline_row_drag(&mut h, from);
        h.input_mut().events.push(Event::PointerMoved(to));
        h.step();
        if escape {
            key(&mut h, egui::Key::Escape, Default::default());
        } else {
            // egui stops its drag on another button's release too. It isn't a layer drop.
            for pressed in [true, false] {
                h.input_mut().events.push(Event::PointerButton { pos: to, button: egui::PointerButton::Secondary, pressed, modifiers: Default::default() });
                h.step();
            }
        }
        assert_eq!(timeline_layer_order(&h), before, "cancellation must not arrange layers");
        assert_ne!(h.output().platform_output.cursor_icon, egui::CursorIcon::Grabbing);
        release_timeline_row_drag(&mut h, to);
        assert_eq!(timeline_layer_order(&h), before, "a later release must not replay a cancelled drag");
        assert_eq!(h.state().session.history.undo.len(), steps);
    }
}

#[test]
fn timeline_rows_drag_cancels_when_a_modal_opens() {
    let mut h = harness();
    let before = timeline_layer_order(&h);
    let from = timeline_layer_row(&h, before[0]).center();
    let row = timeline_layer_row(&h, before[1]);
    let to = row.center() + vec2(0.0, row.height() * 0.4);
    let steps = h.state().session.history.undo.len();
    start_timeline_row_drag(&mut h, from);
    let (modifiers, shortcut) = effectcraft_ui_egui::menus::parse_shortcut("Cmd+Alt+;").unwrap();
    key(&mut h, shortcut, modifiers);
    assert_eq!(h.state().dialog, Some(effectcraft_ui_egui::Dialog::Settings));
    assert!(!h.ctx.read_response(egui::Id::unique(("row", before[0]))).unwrap().enabled(), "the modal disables the Timeline row");
    assert!(h.ctx.input(|i| i.pointer.primary_down()), "the modal opened during the held drag");
    release_timeline_row_drag(&mut h, to);
    assert_eq!(timeline_layer_order(&h), before, "a release behind the modal must not arrange layers");
    assert_eq!(h.state().session.history.undo.len(), steps);
    key(&mut h, egui::Key::Escape, Default::default());
    assert!(h.state().dialog.is_none());
    assert_eq!(timeline_layer_order(&h), before, "closing the modal must not replay the drag");
    assert_ne!(h.output().platform_output.cursor_icon, egui::CursorIcon::Grabbing);
    let from = timeline_layer_row(&h, before[0]).center();
    let row = timeline_layer_row(&h, before[1]);
    drag(&mut h, from, row.center() + vec2(0.0, row.height() * 0.4));
    assert_eq!(timeline_layer_order(&h), [before[1], before[0]]);
    assert_eq!(h.state().session.history.undo.len(), steps + 1);
}

#[test]
fn timeline_rows_drag_does_not_replay_a_release_while_hidden() {
    use effectcraft_ui_egui::dock::PanelKind;
    let mut h = harness();
    let before = timeline_layer_order(&h);
    let from = timeline_layer_row(&h, before[0]).center();
    let steps = h.state().session.history.undo.len();
    start_timeline_row_drag(&mut h, from);
    h.state_mut().close_panel(PanelKind::Timeline);
    h.run_steps(2);
    assert!(h.state().auto.find("timeline.layerMarquee").is_none());
    release_timeline_row_drag(&mut h, from);
    h.state_mut().show_panel(PanelKind::Timeline);
    h.run_steps(3);
    assert_eq!(timeline_layer_order(&h), before);
    assert_eq!(h.state().session.history.undo.len(), steps);
    assert_ne!(h.output().platform_output.cursor_icon, egui::CursorIcon::Grabbing);
    let from = timeline_layer_row(&h, before[0]).center();
    let row = timeline_layer_row(&h, before[1]);
    drag(&mut h, from, row.center() + vec2(0.0, row.height() * 0.4));
    assert_eq!(timeline_layer_order(&h), [before[1], before[0]]);
    assert_eq!(h.state().session.history.undo.len(), steps + 1);
}

#[test]
fn timeline_rows_drag_cancels_when_the_composition_changes() {
    let mut h = harness();
    let original = h.state().session.active_comp_id().unwrap();
    let before = timeline_layer_order(&h);
    h.state_mut().session.execute("comp.new", json!({"name": "Other", "width": 640, "height": 360, "duration": 4})).unwrap();
    h.state_mut().session.execute("layer.newSolid", json!({"name": "Other layer", "color": "#406080", "width": 80, "height": 80})).unwrap();
    let other = h.state().session.active_comp_id().unwrap();
    let other_before = timeline_layer_order(&h);
    h.state_mut().session.execute("comp.open", json!({"comp": original.0})).unwrap();
    h.run_steps(3);
    let from = timeline_layer_row(&h, before[0]).center();
    let steps = h.state().session.history.undo.len();
    start_timeline_row_drag(&mut h, from);
    h.state_mut().session.execute("comp.open", json!({"comp": other.0})).unwrap();
    h.run_steps(2);
    assert_ne!(h.output().platform_output.cursor_icon, egui::CursorIcon::Grabbing);
    release_timeline_row_drag(&mut h, from);
    assert_eq!(timeline_layer_order(&h), other_before);
    h.state_mut().session.execute("comp.open", json!({"comp": original.0})).unwrap();
    h.run_steps(3);
    assert_eq!(timeline_layer_order(&h), before);
    assert_eq!(h.state().session.history.undo.len(), steps);
    assert_ne!(h.output().platform_output.cursor_icon, egui::CursorIcon::Grabbing);
}

fn layer_id(h: &Harness<'_, EffectcraftApp>, name: &str) -> u64 {
    h.state().session.active_comp().unwrap().layers.iter().find(|l| l.name == name).unwrap().id.0
}

/// Uid of a layer's property by match path (`transform/position`).
fn prop_uid(h: &Harness<'_, EffectcraftApp>, layer: &str, path: &str) -> u64 {
    let id = layer_id(h, layer);
    h.state().session.active_comp().unwrap().layer(LayerId(id)).unwrap().props.prop(path).unwrap().uid
}

/// Is the property's row on screen in the Timeline?
fn shown(h: &Harness<'_, EffectcraftApp>, uid: u64) -> bool {
    h.state().auto.find(&format!("timeline.prop.{uid}.stopwatch")).is_some()
}

fn key(h: &mut Harness<'_, EffectcraftApp>, key: egui::Key, modifiers: egui::Modifiers) {
    h.input_mut().events.push(Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers });
    h.input_mut().events.push(Event::Key { key, physical_key: None, pressed: false, repeat: false, modifiers });
    h.run_steps(2);
}

#[test]
fn timeline_twirl_arrows_open_layers_and_groups() {
    let mut h = harness();
    let id = layer_id(&h, "Box");
    let transform = {
        let comp = h.state().session.active_comp().unwrap().clone();
        comp.layer(LayerId(id)).unwrap().props.sub("transform").unwrap().uid
    };
    let at = rect(&h, &format!("timeline.layer.{id}.twirl")).center();
    click(&mut h, at);
    assert!(h.state().ui.timeline.open_layers.contains(&id), "the layer twirls open");
    let at = rect(&h, &format!("timeline.group.{transform}.twirl")).center();
    click(&mut h, at);
    for p in ["anchor", "position", "scale", "rotation", "opacity"] {
        assert!(shown(&h, prop_uid(&h, "Box", &format!("transform/{p}"))), "{p} row");
    }
    // And closed again.
    let at = rect(&h, &format!("timeline.layer.{id}.twirl")).center();
    click(&mut h, at);
    h.run_steps(2);
    assert!(!h.state().ui.timeline.open_layers.contains(&id));
    assert!(!shown(&h, prop_uid(&h, "Box", "transform/position")));
}

#[test]
fn command_clicking_a_group_twirl_opens_its_whole_tree() {
    // Cmd-click (or Alt-click) the arrow of Effects, Contents, Masks…: every group under it
    // twirls open with it, and closed again with it.
    let mut h = harness();
    let id = layer_id(&h, "Box");
    h.state_mut().session.execute("effect.apply", json!({"effect": "Color Grading", "layers": [id]})).unwrap();
    fn walk(g: &effectcraft_engine::project::PropGroup, out: &mut Vec<u64>) {
        for sg in g.groups() {
            out.push(sg.uid);
            walk(sg, out);
        }
    }
    let (effects, inner, transform) = {
        let comp = h.state().session.active_comp().unwrap().clone();
        let props = &comp.layer(LayerId(id)).unwrap().props;
        let fx = props.sub("effects").unwrap();
        let mut inner = vec![];
        walk(fx, &mut inner);
        (fx.uid, inner, props.sub("transform").unwrap().uid)
    };
    assert!(inner.len() > 1, "the effect has twirl-down groups of its own");
    let at = rect(&h, &format!("timeline.layer.{id}.twirl")).center();
    click(&mut h, at);
    let at = rect(&h, &format!("timeline.group.{effects}.twirl")).center();
    let cmd_click = |h: &mut Harness<'_, EffectcraftApp>| {
        h.input_mut().events.push(Event::ModifiersChanged(egui::Modifiers::COMMAND));
        h.input_mut().events.push(Event::PointerMoved(at));
        h.step();
        for pressed in [true, false] {
            h.input_mut().events.push(Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::COMMAND });
            h.step();
        }
        h.input_mut().events.push(Event::ModifiersChanged(Default::default()));
        h.step();
    };
    cmd_click(&mut h);
    let open = h.state().ui.timeline.open_groups.clone();
    assert!(open.contains(&effects), "Effects twirls open");
    assert!(inner.iter().all(|u| open.contains(u)), "and so does everything under it");
    assert!(!open.contains(&transform), "other groups stay as they were");
    cmd_click(&mut h);
    let open = h.state().ui.timeline.open_groups.clone();
    assert!(!open.contains(&effects) && !inner.iter().any(|u| open.contains(u)), "Cmd-click again closes the tree");
}

#[test]
fn timeline_rename_commits_on_enter_and_on_click_away() {
    // The rename field (double-click a name, or Enter on a selected layer) used to grab the
    // keyboard every frame: clicking away or Enter could never leave it. (The harness can't
    // double-click — its frames are longer than a double-click — so this opens it with Enter.)
    let mut h = harness();
    h.state_mut().session.execute("layer.newNull", json!({"name": "Ctrl"})).unwrap();
    let id = layer_id(&h, "Ctrl");
    let name = |h: &Harness<'_, EffectcraftApp>| h.state().session.active_comp().unwrap().layer(LayerId(id)).unwrap().name.clone();
    let rename = |h: &mut Harness<'_, EffectcraftApp>| {
        h.state_mut().session.execute("layer.select", json!({"layers": [id]})).unwrap();
        h.run_steps(2);
        key(h, egui::Key::Enter, Default::default());
        h.run_steps(1);
        assert!(h.ctx.memory(|m| m.focused().is_some()), "the name field has focus");
    };
    // The whole name is selected: typing replaces it; Enter commits and frees the keyboard.
    rename(&mut h);
    h.input_mut().events.push(Event::Text("Rig".into()));
    h.step();
    key(&mut h, egui::Key::Enter, Default::default());
    assert_eq!(name(&h), "Rig");
    assert!(h.ctx.memory(|m| m.focused().is_none()), "the field let go of the keyboard");
    key(&mut h, egui::Key::P, Default::default());
    assert_eq!(h.state().ui.timeline.reveal, vec!["position"], "P works after renaming");
    // Clicking away commits too.
    rename(&mut h);
    h.input_mut().events.push(Event::Text("Hand".into()));
    h.step();
    let away = rect(&h, "viewer.comp").center();
    click(&mut h, away);
    assert_eq!(name(&h), "Hand");
    assert!(h.ctx.memory(|m| m.focused().is_none()));
    // Escape cancels.
    rename(&mut h);
    h.input_mut().events.push(Event::Text("Nope".into()));
    h.step();
    key(&mut h, egui::Key::Escape, Default::default());
    assert_eq!(name(&h), "Hand");
}

/// Press `k` twice within one frame (a quick double press: the harness' frames are long).
fn key_twice(h: &mut Harness<'_, EffectcraftApp>, k: egui::Key) {
    for _ in 0..2 {
        h.input_mut().events.push(Event::Key { key: k, physical_key: None, pressed: true, repeat: false, modifiers: Default::default() });
        h.input_mut().events.push(Event::Key { key: k, physical_key: None, pressed: false, repeat: false, modifiers: Default::default() });
    }
    h.run_steps(2);
}

#[test]
fn property_shortcuts_reveal_and_key_transform_properties() {
    let mut h = harness();
    h.state_mut().use_manual_clock();
    h.run_steps(1);
    let wait = |h: &mut Harness<'_, EffectcraftApp>| {
        h.state_mut().clock_mut().advance(1.0);
        h.run_steps(2);
    };
    h.state_mut().session.execute("layer.select", json!({"layers": ["Box"]})).unwrap();
    h.run_steps(2);
    let t = |h: &Harness<'_, EffectcraftApp>, p: &str| shown(h, prop_uid(h, "Box", &format!("transform/{p}")));
    let only = |h: &Harness<'_, EffectcraftApp>, want: &[&str]| {
        for p in ["anchor", "position", "scale", "rotation", "opacity"] {
            assert_eq!(t(h, p), want.contains(&p), "{p} shown? want {want:?}");
        }
    };
    let none = egui::Modifiers::default();
    key(&mut h, egui::Key::P, none);
    only(&h, &["position"]);
    key(&mut h, egui::Key::S, egui::Modifiers::SHIFT);
    only(&h, &["position", "scale"]);
    let pos_keys = |h: &Harness<'_, EffectcraftApp>| {
        let id = layer_id(h, "Box");
        h.state().session.active_comp().unwrap().layer(LayerId(id)).unwrap().props.prop("transform/position").unwrap().keys.len()
    };
    let alt_shift = egui::Modifiers { alt: true, shift: true, ..Default::default() };
    key(&mut h, egui::Key::P, alt_shift);
    assert_eq!(pos_keys(&h), 1);
    key(&mut h, egui::Key::P, alt_shift);
    assert_eq!(pos_keys(&h), 0);
    h.state_mut().session.execute("prop.addKey", json!({"layer": "Box", "path": "transform/opacity", "time": 0, "value": 50})).unwrap();
    h.state_mut().session.execute("prop.addKey", json!({"layer": "Box", "path": "transform/opacity", "time": 1, "value": 100})).unwrap();
    h.run_steps(2);
    key(&mut h, egui::Key::U, none);
    only(&h, &["opacity"]);
    wait(&mut h);
    key(&mut h, egui::Key::U, none);
    only(&h, &[]);
    h.state_mut().session.execute("prop.set", json!({"layer": "Box", "path": "transform/rotation", "value": 30})).unwrap();
    wait(&mut h);
    key_twice(&mut h, egui::Key::U);
    assert!(t(&h, "opacity") && t(&h, "rotation"), "UU: animated and changed properties");
    assert!(!t(&h, "scale"), "an untouched property stays hidden");
    wait(&mut h);
    key(&mut h, egui::Key::Backtick, egui::Modifiers::COMMAND);
    let id = layer_id(&h, "Box");
    assert!(h.state().ui.timeline.open_layers.contains(&id) && h.state().ui.timeline.reveal.is_empty());
    key(&mut h, egui::Key::Backtick, egui::Modifiers::COMMAND);
    assert!(!h.state().ui.timeline.open_layers.contains(&id));
}

#[test]
fn double_press_shortcuts_reveal_their_second_set() {
    let mut h = harness();
    h.state_mut().use_manual_clock();
    h.run_steps(1);
    let wait = |h: &mut Harness<'_, EffectcraftApp>| {
        h.state_mut().clock_mut().advance(1.0);
        h.run_steps(2);
    };
    h.state_mut().session.execute("layer.select", json!({"layers": ["Box"]})).unwrap();
    h.state_mut().session.execute("prop.setExpression", json!({"layer": "Box", "path": "transform/scale", "expression": "value"})).unwrap();
    h.run_steps(2);
    let reveal = |h: &Harness<'_, EffectcraftApp>| h.state().ui.timeline.reveal.clone();
    key_twice(&mut h, egui::Key::E);
    assert_eq!(reveal(&h), vec!["expressions"]);
    assert!(shown(&h, prop_uid(&h, "Box", "transform/scale")));
    wait(&mut h);
    key_twice(&mut h, egui::Key::T);
    assert_eq!(reveal(&h), vec!["maskOpacity"]);
    wait(&mut h);
    key(&mut h, egui::Key::M, Default::default());
    assert_eq!(reveal(&h), vec!["maskPath"]);
    wait(&mut h);
    key_twice(&mut h, egui::Key::M);
    assert_eq!(reveal(&h), vec!["masks"]);
}

/// Drag through `path` with `modifiers` held (press at the first point, release at the last).
fn drag_path(h: &mut Harness<'_, EffectcraftApp>, path: &[Pos2], modifiers: egui::Modifiers) {
    h.input_mut().events.push(Event::ModifiersChanged(modifiers));
    h.input_mut().events.push(Event::PointerMoved(path[0]));
    h.input_mut().events.push(Event::PointerButton { pos: path[0], button: egui::PointerButton::Primary, pressed: true, modifiers });
    h.step();
    for w in path.windows(2) {
        for i in 1..=6 {
            h.input_mut().events.push(Event::PointerMoved(w[0] + (w[1] - w[0]) * (i as f32 / 6.0)));
            h.step();
        }
    }
    let end = *path.last().unwrap();
    h.input_mut().events.push(Event::PointerButton { pos: end, button: egui::PointerButton::Primary, pressed: false, modifiers });
    h.run_steps(2);
    // The keys come up after the button, as a hand does.
    h.input_mut().events.push(Event::ModifiersChanged(Default::default()));
    h.step();
}

/// Issue #63: a bounding-box handle scales about the anchor point so the grabbed corner follows
/// the pointer, relative to the scale the drag began with: dragging through the anchor and back
/// out recovers (it used to stick at 0), edges scale one axis, Shift keeps the proportions.
#[test]
fn handle_drags_scale_about_the_anchor_and_follow_the_pointer() {
    let mut h = harness();
    let box_id = h.state().session.active_comp().unwrap().layers[0].id;
    let set = |h: &mut Harness<'_, EffectcraftApp>, path: &str, v: serde_json::Value| {
        h.state_mut().session.execute("prop.set", json!({"layer": box_id.0, "path": path, "value": v})).unwrap();
    };
    let scale = |h: &Harness<'_, EffectcraftApp>| {
        let l = h.state().session.active_comp().unwrap().layer(box_id).unwrap().clone();
        l.props.prop("transform/scale").unwrap().value.as_vec3()
    };
    let close = |a: [f64; 3], b: [f64; 2]| (a[0] - b[0]).abs() < 1.0 && (a[1] - b[1]).abs() < 1.0;
    h.state_mut().session.execute("layer.select", json!({"layers": [box_id.0]})).unwrap();
    // The 80×80 box is centred at (320, 180) with its anchor in the middle.
    h.state_mut().session.execute("view.snapping", json!({"value": false})).unwrap();
    h.run_steps(2);
    let undo0 = h.state().session.history.undo.len();
    // Bottom-right corner (360, 220) to (400, 260): twice as far from the anchor.
    let corner = rect(&h, &format!("viewer.handle.{}.2", box_id.0)).center();
    let path = [corner, screen(&h, [400.0, 260.0])];
    drag_path(&mut h, &path, Default::default());
    assert!(close(scale(&h), [200.0, 200.0]), "{:?}", scale(&h));
    assert_eq!(h.state().session.history.undo.len(), undo0 + 1, "one undo step per drag");
    // Through the anchor (scale ≈ 0) and back out to 1.5×: the layer follows, nothing sticks.
    set(&mut h, "transform/scale", json!([100, 100, 100]));
    h.run_steps(2);
    let corner = rect(&h, &format!("viewer.handle.{}.2", box_id.0)).center();
    let path = [corner, screen(&h, [320.0, 180.0]), screen(&h, [300.0, 170.0]), screen(&h, [380.0, 240.0])];
    drag_path(&mut h, &path, Default::default());
    assert!(close(scale(&h), [150.0, 150.0]), "{:?}", scale(&h));
    // Past the anchor the layer flips, as in After Effects.
    set(&mut h, "transform/scale", json!([100, 100, 100]));
    h.run_steps(2);
    let corner = rect(&h, &format!("viewer.handle.{}.2", box_id.0)).center();
    let path = [corner, screen(&h, [280.0, 140.0])];
    drag_path(&mut h, &path, Default::default());
    assert!(close(scale(&h), [-100.0, -100.0]), "{:?}", scale(&h));
    // The right edge (handle 5) scales x only.
    set(&mut h, "transform/scale", json!([100, 100, 100]));
    h.run_steps(2);
    let edge = rect(&h, &format!("viewer.handle.{}.5", box_id.0)).center();
    let path = [edge, screen(&h, [380.0, 200.0])];
    drag_path(&mut h, &path, Default::default());
    assert!(close(scale(&h), [150.0, 100.0]), "{:?}", scale(&h));
    // Shift on a corner keeps the proportions: the pointer's place along the diagonal.
    set(&mut h, "transform/scale", json!([100, 100, 100]));
    h.run_steps(2);
    let corner = rect(&h, &format!("viewer.handle.{}.2", box_id.0)).center();
    let path = [corner, screen(&h, [400.0, 230.0])];
    drag_path(&mut h, &path, egui::Modifiers::SHIFT);
    assert!(close(scale(&h), [162.5, 162.5]), "{:?}", scale(&h));
}

/// #2860: Shift on an edge handle keeps the proportions as it does on a corner: the ratio comes
/// from the pointer along the handle's own axis and applies to both, about the anchor point
/// wherever that is, to every selected layer; the handle still snaps.
#[test]
fn shift_on_an_edge_handle_keeps_the_proportions() {
    let mut h = harness();
    let layers = h.state().session.active_comp().unwrap().layers.iter().map(|l| l.id).collect::<Vec<_>>();
    let (box_id, plate) = (layers[0], layers[1]);
    let scale = |h: &Harness<'_, EffectcraftApp>, id: LayerId| {
        let l = h.state().session.active_comp().unwrap().layer(id).unwrap().clone();
        l.props.prop("transform/scale").unwrap().value.as_vec3()
    };
    let set = |h: &mut Harness<'_, EffectcraftApp>, id: LayerId, path: &str, v: serde_json::Value| {
        h.state_mut().session.execute("prop.set", json!({"layer": id.0, "path": path, "value": v})).unwrap();
    };
    // Shift-drag the box's `handle` to `to` (comp pixels), from the scale `from`.
    let drag = |h: &mut Harness<'_, EffectcraftApp>, handle: usize, from: [f64; 2], to: [f32; 2]| {
        set(h, box_id, "transform/scale", json!([from[0], from[1], 100]));
        h.run_steps(2);
        let edge = rect(h, &format!("viewer.handle.{}.{handle}", box_id.0)).center();
        let to = screen(h, to);
        drag_path(h, &[edge, to], egui::Modifiers::SHIFT);
        scale(h, box_id)
    };
    let close = |a: [f64; 3], b: [f64; 2]| (a[0] - b[0]).abs() < 1.0 && (a[1] - b[1]).abs() < 1.0;
    h.state_mut().session.execute("layer.select", json!({"layers": [box_id.0]})).unwrap();
    h.state_mut().session.execute("view.snapping", json!({"value": false})).unwrap();
    // The 80×80 box spans (280, 140)–(360, 220), its anchor in the middle at (320, 180). Each
    // edge counts along its own axis: the pointer's other coordinate doesn't matter.
    for (handle, to, want) in [
        (5, [380.0, 200.0], 150.0), // the right edge, 40 px from the anchor, to 60
        (7, [260.0, 170.0], 150.0), // the left
        (6, [300.0, 240.0], 150.0), // the bottom
        (4, [340.0, 100.0], 200.0), // the top, to 80
    ] {
        let s = drag(&mut h, handle, [100.0, 100.0], to);
        assert!(close(s, [want, want]), "handle {handle}: {s:?}");
    }
    // A layer that isn't square keeps its own proportions.
    let s = drag(&mut h, 5, [200.0, 100.0], [440.0, 180.0]);
    assert!(close(s, [300.0, 150.0]), "{s:?}");
    // Past the anchor both axes flip, as a corner's do.
    let s = drag(&mut h, 5, [100.0, 100.0], [280.0, 180.0]);
    assert!(close(s, [-100.0, -100.0]), "{s:?}");

    // The right edge snaps to the comp's, with the anchor off centre too (20 px left of the right
    // edge): x reaches 640.
    set(&mut h, box_id, "transform/anchor", json!([60, 50, 0]));
    h.state_mut().session.execute("view.snapping", json!({"value": true})).unwrap();
    let s = drag(&mut h, 5, [100.0, 100.0], [637.0, 180.0]);
    assert!((s[0] - 1600.0).abs() < 0.01 && (s[1] - 1600.0).abs() < 0.01, "{s:?}");
    set(&mut h, box_id, "transform/anchor", json!([40, 40, 0]));
    let s = drag(&mut h, 5, [100.0, 100.0], [637.0, 200.0]);
    assert!((s[0] - 800.0).abs() < 0.01 && (s[1] - 800.0).abs() < 0.01, "{s:?}");
    h.state_mut().session.execute("view.snapping", json!({"value": false})).unwrap();

    // The other selected layers scale by the same ratio, keeping their own proportions, in one
    // undo step.
    set(&mut h, plate, "transform/scale", json!([50, 80, 100]));
    h.state_mut().session.execute("layer.select", json!({"layers": [box_id.0, plate.0]})).unwrap();
    set(&mut h, box_id, "transform/scale", json!([100, 100, 100]));
    h.run_steps(2);
    let edge = rect(&h, &format!("viewer.handle.{}.5", box_id.0)).center();
    let to = screen(&h, [380.0, 180.0]);
    drag_path(&mut h, &[edge, to], egui::Modifiers::SHIFT);
    assert!(close(scale(&h, box_id), [150.0, 150.0]), "{:?}", scale(&h, box_id));
    assert!(close(scale(&h, plate), [75.0, 120.0]), "{:?}", scale(&h, plate));
    h.state_mut().session.execute("edit.undo", json!({})).unwrap();
    assert!(close(scale(&h, box_id), [100.0, 100.0]), "one undo step: {:?}", scale(&h, box_id));
    assert!(close(scale(&h, plate), [50.0, 80.0]), "one undo step: {:?}", scale(&h, plate));
}

/// #491: with several layers selected, a handle drag scales all of them by the same ratio, each
/// about its own anchor point, in one undo step.
#[test]
fn handle_drags_scale_every_selected_layer() {
    let mut h = harness();
    let layers = h.state().session.active_comp().unwrap().layers.iter().map(|l| l.id).collect::<Vec<_>>();
    let (box_id, plate) = (layers[0], layers[1]);
    let scale = |h: &Harness<'_, EffectcraftApp>, id: LayerId| {
        let l = h.state().session.active_comp().unwrap().layer(id).unwrap().clone();
        l.props.prop("transform/scale").unwrap().value.as_vec3()
    };
    h.state_mut().session.execute("prop.set", json!({"layer": plate.0, "path": "transform/scale", "value": [50, 50, 100]})).unwrap();
    h.state_mut().session.execute("layer.select", json!({"layers": [box_id.0, plate.0]})).unwrap();
    h.state_mut().session.execute("view.snapping", json!({"value": false})).unwrap();
    h.run_steps(2);
    let undo0 = h.state().session.history.undo.len();
    // The box's bottom-right corner (360, 220) to (400, 260): twice the box's size.
    let corner = rect(&h, &format!("viewer.handle.{}.2", box_id.0)).center();
    let to = screen(&h, [400.0, 260.0]);
    drag_path(&mut h, &[corner, to], Default::default());
    let (b, p) = (scale(&h, box_id), scale(&h, plate));
    assert!((b[0] - 200.0).abs() < 1.0 && (b[1] - 200.0).abs() < 1.0, "{b:?}");
    assert!((p[0] - 100.0).abs() < 1.0 && (p[1] - 100.0).abs() < 1.0, "the other layer doubles too: {p:?}");
    assert_eq!(h.state().session.history.undo.len(), undo0 + 1, "one undo step");
}

/// #252: with snapping on, a dragged handle snaps to the comp's corners and edges (and other
/// layers'), so a layer scales exactly to the comp; Shift keeps the proportions and still lands
/// on the comp's size.
#[test]
fn handle_drags_snap_to_the_comp_edges() {
    let mut h = harness();
    h.state_mut().session.execute("view.snapping", json!({"value": true})).unwrap();
    let box_id = h.state().session.active_comp().unwrap().layers[0].id.0;
    let scale = |h: &Harness<'_, EffectcraftApp>, id: u64| {
        let l = h.state().session.active_comp().unwrap().layer(LayerId(id)).unwrap().clone();
        l.props.prop("transform/scale").unwrap().value.as_vec3()
    };
    let close = |a: [f64; 3], b: [f64; 2]| (a[0] - b[0]).abs() < 0.01 && (a[1] - b[1]).abs() < 0.01;
    let drag_handle = |h: &mut Harness<'_, EffectcraftApp>, id: u64, handle: usize, to: [f32; 2], mods: egui::Modifiers| {
        h.state_mut().session.execute("prop.set", json!({"layer": id, "path": "transform/scale", "value": [100, 100, 100]})).unwrap();
        h.state_mut().session.execute("layer.select", json!({"layers": [id]})).unwrap();
        h.run_steps(2);
        let from = rect(h, &format!("viewer.handle.{id}.{handle}")).center();
        let to = screen(h, to);
        drag_path(h, &[from, to], mods);
        scale(h, id)
    };
    // The 80×80 box at the comp centre: its bottom right corner (360, 220) dropped 3 px inside
    // the comp's (640, 360) lands on it, its right edge 3 px inside the comp's right edge too.
    let s = drag_handle(&mut h, box_id, 2, [637.0, 357.0], Default::default());
    assert!(close(s, [800.0, 450.0]), "{s:?}");
    let s = drag_handle(&mut h, box_id, 5, [637.0, 200.0], Default::default());
    assert!(close(s, [800.0, 100.0]), "{s:?}");
    // Snapping off: where the pointer is.
    h.state_mut().session.execute("view.snapping", json!({"value": false})).unwrap();
    let s = drag_handle(&mut h, box_id, 2, [637.0, 357.0], Default::default());
    assert!(s[0] < 795.0, "{s:?}");
    h.state_mut().session.execute("view.snapping", json!({"value": true})).unwrap();
    // A comp-shaped layer at 110 % Shift-scaled down by its corner to 3 px outside the comp's:
    // the comp's size exactly.
    let wide = h.state_mut().session.execute("layer.newSolid", json!({"name": "Wide", "color": "#20e040", "width": 640, "height": 360})).unwrap()["layer"]
        .as_u64()
        .unwrap();
    h.state_mut().session.execute("prop.set", json!({"layer": wide, "path": "transform/scale", "value": [110, 110, 100]})).unwrap();
    h.state_mut().session.execute("layer.select", json!({"layers": [wide]})).unwrap();
    h.run_steps(2);
    let path = [rect(&h, &format!("viewer.handle.{wide}.2")).center(), screen(&h, [643.0, 362.0])];
    drag_path(&mut h, &path, egui::Modifiers::SHIFT);
    let s = scale(&h, wide);
    assert!(close(s, [100.0, 100.0]), "{s:?}");
}

/// Each bounding-box handle shows the resize cursor along the direction it scales, turning with
/// the layer (#393: every handle showed the north-west / south-east cursor).
#[test]
fn handle_cursors_follow_each_handle_and_the_layer_rotation() {
    use egui::CursorIcon::{ResizeHorizontal as H, ResizeNeSw as NeSw, ResizeNwSe as NwSe, ResizeVertical as V};
    let mut h = harness();
    let box_id = h.state().session.active_comp().unwrap().layers[0].id.0;
    let set = |h: &mut Harness<'_, EffectcraftApp>, path: &str, v: serde_json::Value| {
        h.state_mut().session.execute("prop.set", json!({"layer": box_id, "path": path, "value": v})).unwrap();
        h.run_steps(2);
    };
    let cursors = |h: &mut Harness<'_, EffectcraftApp>| {
        (0..8)
            .map(|i| {
                let c = rect(h, &format!("viewer.handle.{box_id}.{i}")).center();
                h.input_mut().events.push(Event::PointerMoved(c));
                h.run_steps(2);
                h.output().platform_output.cursor_icon
            })
            .collect::<Vec<_>>()
    };
    h.state_mut().session.execute("layer.select", json!({"layers": [box_id]})).unwrap();
    // A wide box: its corners still take the diagonal cursors.
    set(&mut h, "transform/scale", json!([300, 100, 100]));
    // Corners clockwise from the top left, then the top, right, bottom and left edges.
    assert_eq!(cursors(&mut h), [NwSe, NeSw, NwSe, NeSw, V, H, V, H]);
    set(&mut h, "transform/rotation", json!(90));
    assert_eq!(cursors(&mut h), [NeSw, NwSe, NeSw, NwSe, H, V, H, V], "turned a quarter");
    set(&mut h, "transform/rotation", json!(45));
    assert_eq!(cursors(&mut h), [V, H, V, H, NeSw, NwSe, NeSw, NwSe], "turned an eighth");
}

/// The arrow keys over the Composition panel nudge the selected layer 1 pixel at the viewer's
/// magnification (half a comp pixel at 200 %), Shift+arrow 10, one undo step each (#290).
#[test]
fn arrow_keys_nudge_the_selected_layer_at_the_viewer_magnification() {
    let mut h = harness();
    let box_id = h.state().session.active_comp().unwrap().layers[0].id;
    h.state_mut().session.execute("prop.set", json!({"layer": box_id.0, "path": "transform/position", "value": [100, 100, 0]})).unwrap();
    h.state_mut().session.execute("view.snapping", json!({"value": false})).unwrap();
    h.run_steps(2);
    let at = screen(&h, [100.0, 100.0]);
    click(&mut h, at);
    assert_eq!(h.state().session.state.selected_layers, vec![box_id]);
    let pos = |h: &Harness<'_, EffectcraftApp>| {
        h.state().session.active_comp().unwrap().layer(box_id).unwrap().props.prop("transform/position").unwrap().value.as_vec3()
    };
    let ppp = h.ctx.pixels_per_point();
    h.state_mut().ui.viewer.zoom = Some(1.0 / ppp);
    h.run_steps(2);
    let undo = h.state().session.history.undo.len();
    key(&mut h, egui::Key::ArrowRight, egui::Modifiers::NONE);
    key(&mut h, egui::Key::ArrowDown, egui::Modifiers::SHIFT);
    assert_eq!(pos(&h), [101.0, 110.0, 0.0]);
    assert_eq!(h.state().session.history.undo.len(), undo + 2, "one undo step per press");
    h.state_mut().ui.viewer.zoom = Some(2.0 / ppp);
    h.run_steps(2);
    key(&mut h, egui::Key::ArrowLeft, egui::Modifiers::NONE);
    key(&mut h, egui::Key::ArrowUp, egui::Modifiers::NONE);
    assert_eq!(pos(&h), [100.5, 109.5, 0.0], "sub-pixel steps when zoomed in");
}

/// #1288: with mask points selected the arrow keys move the points, not the layer: 1 pixel at the
/// viewer's magnification in comp space (half a layer pixel on a layer scaled to 200 %), 10 with
/// Shift, one undo step each.
#[test]
fn arrow_keys_nudge_the_selected_mask_points() {
    let mut h = harness();
    let plate = layer_id(&h, "Plate");
    let corners = [[100.0, 60.0], [500.0, 60.0], [500.0, 300.0], [100.0, 300.0]];
    let s = &mut h.state_mut().session;
    s.execute("layer.select", json!({"layers": [plate]})).unwrap();
    s.execute("prop.set", json!({"layer": plate, "path": "transform/scale", "value": [200, 200, 100]})).unwrap();
    s.execute("mask.new", json!({"layer": plate, "vertices": corners, "closed": true})).unwrap();
    let mask = s.active_comp().unwrap().layer(LayerId(plate)).unwrap().masks().unwrap().groups().next().unwrap().uid;
    s.execute("mask.selectVertices", json!({"vertices": [{"layer": plate, "mask": mask, "index": 1}, {"layer": plate, "mask": mask, "index": 2}]})).unwrap();
    let ppp = h.ctx.pixels_per_point();
    h.state_mut().ui.viewer.zoom = Some(1.0 / ppp);
    h.run_steps(2);
    let pos = |h: &Harness<'_, EffectcraftApp>| {
        h.state().session.active_comp().unwrap().layer(LayerId(plate)).unwrap().props.prop("transform/position").unwrap().value.as_vec3()
    };
    let (pos0, undo) = (pos(&h), h.state().session.history.undo.len());
    key(&mut h, egui::Key::ArrowRight, egui::Modifiers::NONE);
    key(&mut h, egui::Key::ArrowDown, egui::Modifiers::SHIFT);
    let path = mask_path(&h, "Plate");
    let near = |a: [f64; 2], b: [f64; 2]| (a[0] - b[0]).abs() < 1e-6 && (a[1] - b[1]).abs() < 1e-6;
    assert!(near(path.vertices[1], [500.5, 65.0]) && near(path.vertices[2], [500.5, 305.0]), "{:?}", path.vertices);
    assert_eq!(path.vertices[0], corners[0], "unselected points stay");
    assert_eq!(pos(&h), pos0, "the layer stays");
    assert_eq!(h.state().session.history.undo.len(), undo + 2, "one undo step per press");
}

/// A comp wider than the GPU's texture limit at Full resolution shows its frame (averaged down
/// into a texture the renderer accepts) instead of failing the upload (#201: 11000×2200).
#[test]
fn full_resolution_frames_wider_than_the_texture_limit_fit() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Wide", "width": 2400, "height": 400, "duration": 1})).unwrap();
    s.execute("layer.newSolid", json!({"name": "Plate", "color": "#406080"})).unwrap();
    let mut h = Harness::builder()
        .with_size(egui::vec2(1600.0, 1000.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(|_| EffectcraftApp::new(s));
    // (egui's font atlas needs 1024.)
    h.input_mut().max_texture_side = Some(1024);
    h.state_mut().session.execute("view.res.full", json!({})).unwrap();
    let full = |h: &mut Harness<'_, EffectcraftApp>| h.state_mut().viewer_pixels().is_some_and(|px| px.size == [2400, 400]);
    for _ in 0..400 {
        h.step();
        if full(&mut h) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(full(&mut h), "the full-size frame is shown (and stays readable): {:?}", h.state().viewer_res());
    assert_eq!(h.state().viewer_texture_size(), Some([800, 134]), "2400×400 averaged by 3");
}

/// #509: ⌘/Ctrl-drag in the Layer panel resizes the Roto Brush (as in After Effects) without
/// painting, the next stroke uses the new size, and the tool options show the Diameter.
#[test]
fn roto_brush_ctrl_drag_resizes_the_brush() {
    let mut h = harness();
    let id = h.state().session.active_comp().unwrap().layers.iter().find(|l| l.name == "Box").unwrap().id.0;
    h.state_mut().session.execute("layer.select", json!({"layers": [id]})).unwrap();
    h.state_mut().ui.layer_panel = Some(id);
    h.state_mut().show_panel(effectcraft_ui_egui::dock::PanelKind::Layer);
    h.state_mut().ui.tool = Tool::RotoBrush;
    h.run_steps(3);
    assert!(h.state().auto.find("header.roto.diameter").is_some(), "the Diameter field");
    let canvas = rect(&h, "layerPanel.canvas");
    let zoom = canvas.width() / 80.0;
    let c = canvas.center();
    h.input_mut().events.push(Event::ModifiersChanged(egui::Modifiers::COMMAND));
    drag(&mut h, c, c + vec2(20.0 * zoom, 0.0));
    h.input_mut().events.push(Event::ModifiersChanged(egui::Modifiers::NONE));
    h.run_steps(2);
    let dia = h.state().session.state.roto.diameter;
    assert!((dia - 40.0).abs() <= 1.0, "a 20 px drag makes a 40 px brush: {dia}");
    let strokes = |h: &Harness<'_, EffectcraftApp>| {
        let l = h.state().session.active_comp().unwrap().layer(LayerId(id)).unwrap().clone();
        let roto = effectcraft_engine::effects::roto::ID;
        let g = l
            .effects()
            .and_then(|fx| fx.groups().find(|g| matches!(&g.kind, effectcraft_engine::project::GroupKind::Effect { effect } if effect == roto)).cloned());
        g.map(|g| effectcraft_engine::effects::roto::data(&effectcraft_engine::effects::flatten_params(&g, &mut |p| p.value.clone())).strokes.clone())
            .unwrap_or_default()
    };
    assert!(strokes(&h).is_empty(), "resizing paints nothing");
    drag(&mut h, c - vec2(10.0 * zoom, 0.0), c + vec2(10.0 * zoom, 0.0));
    let s = strokes(&h);
    assert_eq!(s.len(), 1);
    assert!((s[0].radius - dia / 2.0).abs() < 1e-6, "{} vs {dia}", s[0].radius);
}

/// #553: the Pen slot's tools work on a motion path as in After Effects: Add Vertex (and the
/// Pen) add a keyframe where the path is clicked, Convert Vertex switches a keyframe between
/// Linear and Auto Bezier, Delete Vertex removes it; the pointer is the tool's pen.
#[test]
fn vertex_tools_edit_motion_path_keyframes() {
    let (mut h, box_id) = box_with_motion_path([500.0, 100.0], 3.0);
    let keys = |h: &Harness<'_, EffectcraftApp>| {
        h.state().session.active_comp().unwrap().layer(box_id).unwrap().props.prop("transform/position").unwrap().keys.clone()
    };
    h.state_mut().ui.tool = Tool::PenAdd;
    h.run_steps(3);
    let mid = screen(&h, [300.0, 100.0]);
    h.input_mut().events.push(Event::PointerMoved(mid));
    h.step();
    assert_eq!(h.output().platform_output.cursor_icon, egui::CursorIcon::None, "the pen is painted in place of the system pointer");
    click(&mut h, mid);
    let k = keys(&h);
    assert_eq!(k.len(), 3, "Add Vertex adds a keyframe on the path");
    let v = k[1].value.as_vec3();
    assert!((v[0] - 300.0).abs() < 10.0 && (v[1] - 100.0).abs() < 1.0, "{v:?}");
    assert!((k[1].time.seconds() - 1.0).abs() < 0.1, "{:?}", k[1].time);
    // Convert Vertex: the new key's handles go (Linear), then come back (Auto Bezier).
    h.state_mut().ui.tool = Tool::PenConvert;
    let at = screen(&h, [v[0] as f32, v[1] as f32]);
    click(&mut h, at);
    let k = keys(&h);
    assert!(!k[1].spatial_auto && k[1].spatial_in == [0.0; 3] && k[1].spatial_out == [0.0; 3], "Linear");
    click(&mut h, at);
    assert!(keys(&h)[1].spatial_auto, "Auto Bezier");
    // Delete Vertex removes it.
    h.state_mut().ui.tool = Tool::PenDelete;
    click(&mut h, at);
    assert_eq!(keys(&h).len(), 2);
    // The Pen adds one too.
    h.state_mut().ui.tool = Tool::Pen;
    let quarter = screen(&h, [200.0, 100.0]);
    click(&mut h, quarter);
    assert_eq!(keys(&h).len(), 3);
}

/// With Separate Dimensions on, X and Y Position move the layer, while the combined Position keeps
/// the keys it had before separating, so the motion path has to follow X and Y. Each gets a key the
/// other lacks, and X's lies past the combined Position's last key: a square shows on the X/Y route
/// at every key time of either axis only when the path spans and samples both. A frame dot between
/// keys lies on that route too, and Add Vertex there keys both X and Y. A layer separated before it
/// is animated has a path too.
#[test]
fn separated_motion_path_follows_x_and_y_position() {
    use effectcraft_engine::time::Tick;
    // The playhead past the last key keeps the layer itself away from the dot Add Vertex clicks.
    let (mut h, box_id) = box_with_motion_path([500.0, 100.0], 3.0);
    let s = &mut h.state_mut().session;
    s.execute("prop.separateDimensions", json!({"layer": box_id.0, "value": true})).unwrap();
    s.execute("prop.addKey", json!({"layer": box_id.0, "path": "transform/positionY", "time": 1.0, "value": 250})).unwrap();
    s.execute("prop.addKey", json!({"layer": box_id.0, "path": "transform/positionX", "time": 2.5, "value": 450})).unwrap();
    h.run_steps(3);
    let comp = h.state().session.active_comp().unwrap().clone();
    let props = &comp.layer(box_id).unwrap().props;
    let prop = |path: &str| props.prop(path).unwrap_or_else(|| panic!("no {path}")).clone();
    let (x, y, combined) = (prop("transform/positionX"), prop("transform/positionY"), prop("transform/position"));
    let route = |t: Tick| [x.value_at(t).as_f64() as f32, y.value_at(t).as_f64() as f32];
    // Keys land on the nearest frame (2 s is 2.002 s at 29.97 fps): compare at the keys' own times.
    let key_times = [0.0, 1.0, 2.0, 2.5].map(|s| comp.frame_rate.snap_nearest(Tick::from_seconds_f64(s)));
    for (i, t) in key_times.into_iter().enumerate() {
        let at = rect(&h, &format!("viewer.motionPath.{}.{i}", box_id.0)).center();
        assert!(at.distance(screen(&h, route(t))) < 1.0, "key square {i} at {at:?} is off the X/Y route at {}s", t.seconds());
    }
    assert!(h.state().auto.find(&format!("viewer.motionPath.{}.4", box_id.0)).is_none(), "one square per X or Y key time");
    // The viewer puts a frame dot every comp frame from the first key; this one is 15 frames in.
    // The combined Position runs straight along y 100 there, well away from the X/Y route.
    let t = Tick(comp.frame_duration().0 * 15);
    let on_route = route(t);
    let stale = combined.value_at(t).as_vec3();
    assert!((stale[1] - f64::from(on_route[1])).abs() > 50.0, "the routes must differ here: {stale:?} vs {on_route:?}");
    h.state_mut().ui.tool = Tool::PenAdd;
    h.run_steps(2);
    let at = screen(&h, on_route);
    click(&mut h, at);
    let props = &h.state().session.active_comp().unwrap().layer(box_id).unwrap().props;
    for path in ["transform/positionX", "transform/positionY"] {
        let times: Vec<f64> = props.prop(path).unwrap().keys.iter().map(|k| k.time.seconds()).collect();
        assert!(times.iter().any(|s| (s - t.seconds()).abs() < 1e-6), "Add Vertex on the X/Y route keys {path} at {}s: {times:?}", t.seconds());
    }
    assert_eq!(props.prop("transform/position").unwrap().keys.len(), 2, "the unused combined Position gets no key");
    // Separated before it is animated, the Plate's combined Position has no keys at all: whether it
    // has a motion path has to depend on X and Y Position's keys alone.
    let plate = layer_id(&h, "Plate");
    let s = &mut h.state_mut().session;
    s.execute("layer.select", json!({"layers": [plate]})).unwrap();
    s.execute("prop.separateDimensions", json!({"layer": plate, "value": true})).unwrap();
    for (time, value) in [(0.0, 100), (2.0, 500)] {
        s.execute("prop.addKey", json!({"layer": plate, "path": "transform/positionX", "time": time, "value": value})).unwrap();
    }
    h.run_steps(3);
    assert!(h.state().auto.find(&format!("viewer.motionPath.{plate}.1")).is_some(), "X Position's second key has its square");
}

/// #882: at 100 % (and 200 %) on a scaled display the frame's corner sits on a physical pixel, so
/// every comp pixel covers whole screen pixels instead of being blended with its neighbour.
#[test]
fn frame_sits_on_the_physical_pixel_grid() {
    for ppp in [1.0f32, 1.25, 1.5] {
        let mut s = Session::default();
        s.execute("comp.new", json!({"name": "Grid", "width": 301, "height": 201, "duration": 1})).unwrap();
        let mut h = Harness::builder()
            .with_size(egui::vec2(1600.0, 1000.0))
            .with_pixels_per_point(ppp)
            .with_context_setup(effectcraft_ui_egui::framework::install_headless)
            .build_eframe(move |_| EffectcraftApp::new(s));
        h.run_steps(3);
        for (mag, pan) in [(1.0f32, [0.3f32, 0.37]), (2.0, [-0.45, 0.2])] {
            h.state_mut().ui.viewer.zoom = Some(mag / ppp);
            h.state_mut().ui.viewer.pan = pan;
            h.run_steps(2);
            let c = rect(&h, "viewer.comp");
            for v in [c.min.x * ppp, c.min.y * ppp] {
                assert!((v - v.round()).abs() < 1e-3, "ppp {ppp}, {mag}×: corner at {v} physical px");
            }
            assert!((c.width() * ppp - 301.0 * mag).abs() < 1e-2, "ppp {ppp}, {mag}×: {} physical px wide", c.width() * ppp);
        }
    }
}

/// Magnification ▸ Fit up to 100% keeps fitting as the panel changes size (Maximize Panel), like
/// Fit, and never magnifies past 100%.
#[test]
fn fit_up_to_100_follows_the_maximized_panel() {
    use effectcraft_ui_egui::dock::PanelKind;
    let pick = |h: &mut Harness<'_, EffectcraftApp>| {
        let at = rect(h, "viewer.magnification").center();
        click(h, at);
        let at = rect(h, "viewer.magnification.1").center();
        click(h, at);
        assert_eq!(h.state().ui.viewer.zoom, None, "a fit mode, not a fixed magnification");
        assert!(h.state().ui.viewer.fit_up_to_100);
        h.run_steps(2);
    };
    // A comp larger than the panel: it fills the docked panel, then the maximized one.
    let mut h =
        Harness::builder().with_size(egui::vec2(1600.0, 1000.0)).with_context_setup(effectcraft_ui_egui::framework::install_headless).build_eframe(|_| {
            let mut s = Session::default();
            s.execute("comp.new", json!({"name": "Big", "width": 3840, "height": 2160, "duration": 4})).unwrap();
            EffectcraftApp::new(s)
        });
    h.run_steps(3);
    pick(&mut h);
    let docked = rect(&h, "viewer.comp").width();
    h.state_mut().toggle_maximize(PanelKind::Composition);
    h.run_steps(3);
    let area = rect(&h, "viewer.area");
    let maximized = rect(&h, "viewer.comp");
    assert!(maximized.width() > docked + 100.0, "{docked} -> {}", maximized.width());
    assert!(area.contains_rect(maximized), "{maximized:?} in {area:?}");
    h.state_mut().toggle_maximize(PanelKind::Composition);
    h.run_steps(3);
    assert_eq!(rect(&h, "viewer.comp").width(), docked, "and back when the panel is restored");
    // A comp smaller than the panel stops at 100%.
    let mut h = harness();
    pick(&mut h);
    let ppp = h.ctx.pixels_per_point();
    assert!(rect(&h, "viewer.comp").width() <= 640.0 / ppp + 0.01);
    h.state_mut().toggle_maximize(PanelKind::Composition);
    h.run_steps(3);
    assert!((rect(&h, "viewer.comp").width() - 640.0 / ppp).abs() < 0.01);
}

/// The Rotation tool keeps counting past a full turn, as in After Effects: going round the anchor
/// 1.5 turns clockwise gives 540° (1x +180.0°), going back 2 turns gives −180°, with no jump a
/// revolution back where the pointer crosses the left of the anchor. One drag is one undo step.
#[test]
fn rotate_tool_counts_revolutions_both_ways() {
    let mut h = harness();
    let box_id = h.state().session.active_comp().unwrap().layers[0].id;
    h.state_mut().session.execute("layer.select", json!({"layers": [box_id.0]})).unwrap();
    h.state_mut().ui.tool = Tool::Rotate;
    h.run_steps(2);
    let rotation = |h: &Harness<'_, EffectcraftApp>| {
        h.state().session.active_comp().unwrap().layer(box_id).unwrap().props.prop("transform/rotation").unwrap().value.as_f64()
    };
    let center = screen(&h, [320.0, 180.0]);
    let r = (screen(&h, [350.0, 180.0]) - center).x;
    let at = |deg: f64| center + vec2((deg.to_radians().cos() as f32) * r, (deg.to_radians().sin() as f32) * r);
    let undo_before = h.state().session.history.undo.len();
    let press = center + vec2(r * 0.3, 0.0);
    h.input_mut().events.push(Event::PointerMoved(press));
    h.input_mut().events.push(Event::PointerButton { pos: press, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() });
    h.step();
    let mut seen = vec![];
    let mut walk = |h: &mut Harness<'_, EffectcraftApp>, degs: Vec<f64>| {
        for d in degs {
            h.input_mut().events.push(Event::PointerMoved(at(d)));
            h.step();
            seen.push(rotation(h));
        }
    };
    walk(&mut h, (0..=18).map(|i| i as f64 * 30.0).collect());
    h.step();
    let cw = rotation(&h);
    assert!((cw - 540.0).abs() < 1.0, "1.5 turns clockwise: {cw}");
    walk(&mut h, (1..=24).map(|i| 540.0 - i as f64 * 30.0).collect());
    let end = at(-180.0);
    h.input_mut().events.push(Event::PointerButton { pos: end, button: egui::PointerButton::Primary, pressed: false, modifiers: Default::default() });
    h.run_steps(2);
    let ccw = rotation(&h);
    assert!((ccw + 180.0).abs() < 1.0, "back two turns: {ccw}");
    assert!(seen.windows(2).all(|w| (w[1] - w[0]).abs() <= 40.0), "no jump: {seen:?}");
    assert_eq!(h.state().session.history.undo.len(), undo_before + 1, "one drag, one undo step");
}

/// #2769: the Rotation tool counts the turn from where the button went down, as in After Effects,
/// not from where the drag registered: a first move that sweeps 60° round the anchor turns the
/// layer 60° (it used to drop that sweep, so near the anchor the tool lagged behind the pointer).
#[test]
fn rotate_tool_counts_the_turn_from_the_press() {
    let mut h = harness();
    let box_id = h.state().session.active_comp().unwrap().layers[0].id;
    h.state_mut().session.execute("layer.select", json!({"layers": [box_id.0]})).unwrap();
    h.state_mut().ui.tool = Tool::Rotate;
    h.run_steps(2);
    let center = screen(&h, [320.0, 180.0]);
    let r = (screen(&h, [350.0, 180.0]) - center).x;
    // Press on the box right of its anchor (0°), then one move to 60° clockwise, still on the box.
    let press = center + vec2(r * 0.3, 0.0);
    let to = center + vec2(r * 60f32.to_radians().cos(), r * 60f32.to_radians().sin());
    h.input_mut().events.push(Event::PointerMoved(press));
    h.input_mut().events.push(Event::PointerButton { pos: press, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() });
    h.step();
    h.input_mut().events.push(Event::PointerMoved(to));
    h.step();
    // The gesture applies the previous frame's pointer: hold a frame.
    h.step();
    h.input_mut().events.push(Event::PointerButton { pos: to, button: egui::PointerButton::Primary, pressed: false, modifiers: Default::default() });
    h.run_steps(2);
    let rot = h.state().session.active_comp().unwrap().layer(box_id).unwrap().props.prop("transform/rotation").unwrap().value.as_f64();
    assert!((rot - 60.0).abs() < 1.0, "the whole sweep from the press turns the layer: {rot}");
}

/// #2769: a press right on the anchor point has no direction to count the turn from, so the layer
/// doesn't jump on the first move; the turn counts from where the drag registered.
#[test]
fn rotate_tool_pressed_on_the_anchor_does_not_jump() {
    let mut h = harness();
    let box_id = h.state().session.active_comp().unwrap().layers[0].id;
    h.state_mut().session.execute("layer.select", json!({"layers": [box_id.0]})).unwrap();
    h.state_mut().ui.tool = Tool::Rotate;
    h.run_steps(2);
    let rotation = |h: &Harness<'_, EffectcraftApp>| {
        h.state().session.active_comp().unwrap().layer(box_id).unwrap().props.prop("transform/rotation").unwrap().value.as_f64()
    };
    let center = screen(&h, [320.0, 180.0]);
    let r = (screen(&h, [350.0, 180.0]) - center).x;
    let at = |deg: f32| center + vec2(r * deg.to_radians().cos(), r * deg.to_radians().sin());
    h.input_mut().events.push(Event::PointerMoved(center));
    h.input_mut().events.push(Event::PointerButton { pos: center, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() });
    h.step();
    h.input_mut().events.push(Event::PointerMoved(at(60.0)));
    h.step();
    // The gesture applies the previous frame's pointer: hold a frame.
    h.step();
    let first = rotation(&h);
    assert!(first.abs() < 1.0, "no jump on the first move: {first}");
    h.input_mut().events.push(Event::PointerMoved(at(90.0)));
    h.step();
    h.step();
    let next = rotation(&h);
    assert!((next - 30.0).abs() < 1.0, "then turns with the pointer: {next}");
    h.input_mut().events.push(Event::PointerButton { pos: at(90.0), button: egui::PointerButton::Primary, pressed: false, modifiers: Default::default() });
    h.run_steps(2);
}

/// A harness whose Box is a child of Plate (anchor 320,180) with `plate` set on Plate first, at
/// parent-space position (200, 120). Returns the two layers' ids.
fn rotate_child_harness(plate: serde_json::Value) -> (Harness<'static, EffectcraftApp>, u64, u64) {
    let mut h = harness();
    let (parent, child) = (layer_id(&h, "Plate"), layer_id(&h, "Box"));
    let s = &mut h.state_mut().session;
    for (path, value) in plate.as_object().unwrap() {
        s.execute("prop.set", json!({"layer": parent, "path": format!("transform/{path}"), "value": value})).unwrap();
    }
    s.execute("layer.setParent", json!({"layers": [child], "parent": parent, "compensate": false})).unwrap();
    s.execute("prop.set", json!({"layer": child, "path": "transform/position", "value": [200.0, 120.0]})).unwrap();
    s.execute("layer.select", json!({"layers": [child]})).unwrap();
    h.state_mut().ui.tool = Tool::Rotate;
    h.run_steps(2);
    (h, parent, child)
}

/// Goes round comp point `pivot` with the Rotation tool, 10° clockwise a frame for 400°, starting
/// inside the 80 px box to its right. The rotations of `layers` on each frame, from the pointer's
/// first move on.
fn rotate_round(h: &mut Harness<'static, EffectcraftApp>, pivot: [f32; 2], layers: &[u64]) -> Vec<Vec<f64>> {
    let center = screen(h, pivot);
    let r = (screen(h, [pivot[0] + 30.0, pivot[1]]) - center).x;
    let at = |deg: f64| center + vec2((deg.to_radians().cos() as f32) * r, (deg.to_radians().sin() as f32) * r);
    let press = center + vec2(r * 0.3, 0.0);
    h.input_mut().events.push(Event::PointerMoved(press));
    h.input_mut().events.push(Event::PointerButton { pos: press, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() });
    h.step();
    let mut seen = vec![];
    for i in 0..=40 {
        h.input_mut().events.push(Event::PointerMoved(at(i as f64 * 10.0)));
        h.step();
        let comp = h.state().session.active_comp().unwrap();
        seen.push(layers.iter().map(|l| comp.layer(LayerId(*l)).unwrap().props.prop("transform/rotation").unwrap().value.as_f64()).collect());
    }
    let end = at(400.0);
    h.input_mut().events.push(Event::PointerButton { pos: end, button: egui::PointerButton::Primary, pressed: false, modifiers: Default::default() });
    h.run_steps(2);
    seen
}

/// Layer `i` of `rotate_round` turned by `step`° on every frame once the drag was under way.
fn assert_turns_by(seen: &[Vec<f64>], i: usize, step: f64) {
    let v: Vec<f64> = seen.iter().map(|f| f[i]).collect();
    let live: Vec<f64> = v.iter().copied().skip_while(|x| *x == v[0]).collect();
    assert!(live.len() > 30, "layer {i} hardly turned: {v:?}");
    assert!(live.windows(2).all(|w| (w[1] - w[0] - step).abs() < 0.5), "layer {i} should turn {step}° a frame: {v:?}");
}

/// #2870: a child of a moved parent turns about its anchor where it shows, not about its raw
/// Position read as comp pixels.
#[test]
fn rotate_tool_turns_a_child_of_a_moved_parent_smoothly() {
    let (mut h, _, child) = rotate_child_harness(json!({"position": [420.0, 240.0]}));
    assert_turns_by(&rotate_round(&mut h, [300.0, 180.0], &[child]), 0, 10.0);
}

/// #2870: under a mirrored parent the value runs opposite to the pointer, so the layer on screen
/// still follows it.
#[test]
fn rotate_tool_follows_the_pointer_under_a_flipped_parent() {
    let (mut h, _, child) = rotate_child_harness(json!({"scale": [-100.0, 100.0]}));
    assert_turns_by(&rotate_round(&mut h, [440.0, 120.0], &[child]), 0, -10.0);
}

/// #2870: a parent's rotation offsets the angle but not the turn.
#[test]
fn rotate_tool_turns_a_child_of_a_rotated_parent_smoothly() {
    let (mut h, _, child) = rotate_child_harness(json!({"rotation": 90.0}));
    assert_turns_by(&rotate_round(&mut h, [380.0, 60.0], &[child]), 0, 10.0);
}

/// #2870: a parent's pixel aspect isn't inherited by its child, so it doesn't move the pivot either.
#[test]
fn rotate_tool_ignores_a_parents_pixel_aspect() {
    let mut h = harness();
    let child = layer_id(&h, "Box");
    let s = &mut h.state_mut().session;
    let parent = s.execute("layer.newSolid", json!({"name": "Wide", "color": "#000000", "width": 100, "height": 100, "pixelAspect": 2.0})).unwrap()["layer"]
        .as_u64()
        .unwrap();
    s.execute("layer.setSwitch", json!({"layers": [parent], "switch": "video", "value": false})).unwrap();
    s.execute("prop.set", json!({"layer": parent, "path": "transform/position", "value": [500.0, 300.0]})).unwrap();
    s.execute("layer.setParent", json!({"layers": [child], "parent": parent, "compensate": false})).unwrap();
    s.execute("prop.set", json!({"layer": child, "path": "transform/position", "value": [100.0, 60.0]})).unwrap();
    s.execute("layer.select", json!({"layers": [child]})).unwrap();
    h.state_mut().ui.tool = Tool::Rotate;
    h.run_steps(2);
    assert_turns_by(&rotate_round(&mut h, [550.0, 310.0], &[child]), 0, 10.0);
}

/// #2870: every selected layer turns the same way on screen, whichever way its own parent is
/// flipped: the value of a layer whose parent is mirrored relative to the grabbed one's runs opposite.
#[test]
fn rotate_tool_turns_a_mixed_selection_the_same_way_on_screen() {
    let (mut h, plate, child) = rotate_child_harness(json!({"scale": [-100.0, 100.0]}));
    let s = &mut h.state_mut().session;
    let new = |s: &mut Session, name: &str| {
        s.execute("layer.newSolid", json!({"name": name, "color": "#00ff00", "width": 20, "height": 20})).unwrap()["layer"].as_u64().unwrap()
    };
    let (free, sibling) = (new(s, "Free"), new(s, "Sibling"));
    s.execute("layer.setParent", json!({"layers": [sibling], "parent": plate, "compensate": false})).unwrap();
    s.execute("prop.set", json!({"layer": free, "path": "transform/rotation", "value": 15.0})).unwrap();
    s.execute("layer.select", json!({"layers": [child, free, sibling]})).unwrap();
    h.run_steps(2);
    let seen = rotate_round(&mut h, [440.0, 120.0], &[child, free, sibling]);
    assert_turns_by(&seen, 0, -10.0);
    assert_turns_by(&seen, 1, 10.0);
    assert_turns_by(&seen, 2, -10.0);
}

/// #2870: a 3D child turns about its anchor as the camera shows it, and with its value running
/// opposite under a flipped parent.
#[test]
fn rotate_tool_turns_a_3d_child_about_its_anchor_through_the_camera() {
    let (mut h, _, child) = rotate_child_harness(json!({"scale": [-100.0, 100.0]}));
    let s = &mut h.state_mut().session;
    s.execute("layer.setSwitch", json!({"layers": [child], "switch": "threeD", "value": true})).unwrap();
    let cam = s.execute("layer.newCamera", json!({"name": "Cam", "type": "oneNode"})).unwrap()["layer"].as_u64().unwrap();
    let at = s.active_comp().unwrap().layer(LayerId(cam)).unwrap().props.prop("transform/position").unwrap().value.as_vec3();
    // One comp-plane unit to the right moves everything in the comp plane one pixel to the left.
    s.execute("prop.set", json!({"layer": cam, "path": "transform/position", "value": [at[0] + 100.0, at[1], at[2]]})).unwrap();
    s.execute("layer.select", json!({"layers": [child]})).unwrap();
    h.run_steps(2);
    assert_turns_by(&rotate_round(&mut h, [340.0, 120.0], &[child]), 0, -10.0);
}

/// Mask vertices multi-select with the Selection tool: Shift-click adds a vertex to the
/// selection and Shift-clicking it again removes it; a plain click collapses to one (#1004).
#[test]
fn mask_shift_click_toggles_vertices() {
    use egui::Modifiers;
    let mut h = harness();
    let plate = layer_id(&h, "Plate");
    h.state_mut().session.execute("layer.select", json!({"layers": [plate]})).unwrap();
    h.state_mut()
        .session
        .execute("mask.new", json!({"layer": plate, "vertices": [[100.0, 60.0], [500.0, 60.0], [500.0, 300.0], [100.0, 300.0]], "closed": true}))
        .unwrap();
    h.state_mut().ui.tool = Tool::Selection;
    h.run_steps(2);
    let (p0, p1) = (screen(&h, [100.0, 60.0]), screen(&h, [500.0, 60.0]));
    let shift_click = |h: &mut Harness<'_, EffectcraftApp>, p: Pos2| {
        h.input_mut().events.push(Event::ModifiersChanged(Modifiers::SHIFT));
        h.step();
        h.input_mut().events.push(Event::PointerMoved(p));
        h.input_mut().events.push(Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed: true, modifiers: Modifiers::SHIFT });
        h.step();
        h.input_mut().events.push(Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed: false, modifiers: Modifiers::SHIFT });
        h.step();
        h.input_mut().events.push(Event::ModifiersChanged(Modifiers::NONE));
        h.run_steps(2);
    };
    click(&mut h, p0);
    assert_eq!(h.state().session.state.selected_vertices.len(), 1, "plain click selects one vertex");
    shift_click(&mut h, p1);
    assert_eq!(h.state().session.state.selected_vertices.len(), 2, "shift-click adds a second vertex");
    shift_click(&mut h, p1);
    assert_eq!(h.state().session.state.selected_vertices.len(), 1, "shift-click again removes it");
}

/// Dragging a marquee from empty viewer area selects the mask vertices inside it, additive
/// with Shift, without moving the layer (#1004).
#[test]
fn mask_marquee_selects_vertices() {
    let mut h = harness();
    let plate = layer_id(&h, "Plate");
    let bx = layer_id(&h, "Box");
    // A full-frame layer behind leaves no empty area to start a marquee from: remove it.
    h.state_mut().session.execute("layer.select", json!({"layers": [plate]})).unwrap();
    h.state_mut().session.execute("edit.clear", json!({"layers": [plate]})).unwrap();
    assert_eq!(h.state().session.active_comp().unwrap().layers.len(), 1);
    h.state_mut().session.execute("layer.select", json!({"layers": [bx]})).unwrap();
    h.state_mut()
        .session
        .execute("mask.new", json!({"layer": bx, "vertices": [[10.0, 10.0], [70.0, 10.0], [70.0, 70.0], [10.0, 70.0]], "closed": true}))
        .unwrap();
    h.state_mut().ui.tool = Tool::Selection;
    h.state_mut().session.execute("mask.selectVertices", json!({"vertices": []})).unwrap();
    h.run_steps(2);
    // Mask vertices are layer-local; map vertex 0 to comp space (no rotation, uniform scale).
    let (pp, aa) = {
        let l = h.state().session.active_comp().unwrap().layer(LayerId(bx)).unwrap().clone();
        (l.props.prop("transform/position").unwrap().value.as_vec3(), l.props.prop("transform/anchor").unwrap().value.as_vec3())
    };
    let v0 = [10.0 - aa[0] + pp[0], 10.0 - aa[1] + pp[1]];
    let pos = |h: &Harness<'_, EffectcraftApp>| {
        h.state().session.active_comp().unwrap().layer(LayerId(bx)).unwrap().props.prop("transform/position").unwrap().value.as_vec3()
    };
    let before = pos(&h);
    // Drag a box around the top-left vertex only, starting/ending on empty area.
    let (from, to) = (screen(&h, [(v0[0] - 90.0) as f32, (v0[1] - 50.0) as f32]), screen(&h, [(v0[0] + 10.0) as f32, (v0[1] + 10.0) as f32]));
    drag(&mut h, from, to);
    let sel = &h.state().session.state.selected_vertices;
    assert_eq!(sel.len(), 1, "marquee selects the enclosed vertex: {sel:?}");
    assert_eq!(sel[0].index, 0);
    assert_eq!(pos(&h), before, "the layer does not move under a vertex marquee");
    // Shift-marquee adds the vertices it encloses.
    let v1 = [70.0 - aa[0] + pp[0], 10.0 - aa[1] + pp[1]];
    let (from, to) = (screen(&h, [(v1[0] - 10.0) as f32, (v1[1] - 50.0) as f32]), screen(&h, [(v1[0] + 60.0) as f32, (v1[1] + 50.0) as f32]));
    h.input_mut().events.push(Event::ModifiersChanged(egui::Modifiers::SHIFT));
    h.step();
    h.input_mut().events.push(Event::PointerMoved(from));
    h.input_mut().events.push(Event::PointerButton { pos: from, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::SHIFT });
    h.step();
    for i in 1..=8 {
        h.input_mut().events.push(Event::PointerMoved(from + (to - from) * (i as f32 / 8.0)));
        h.step();
    }
    h.input_mut().events.push(Event::PointerButton { pos: to, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::SHIFT });
    h.step();
    h.input_mut().events.push(Event::ModifiersChanged(egui::Modifiers::NONE));
    h.run_steps(2);
    let sel = &h.state().session.state.selected_vertices;
    assert_eq!(sel.len(), 2, "shift-marquee adds: {sel:?}");
}

/// A null's eye in the Timeline hides it in the Composition viewer, as in After Effects: its box
/// and handles go even while it is selected and a click on its box doesn't pick it; the eye back
/// on brings them back.
#[test]
fn null_eye_hides_it_in_the_viewer() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Nulls", "width": 640, "height": 360, "duration": 4})).unwrap();
    let n = s.execute("layer.newNull", json!({})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.select", json!({"layers": [n]})).unwrap();
    let mut h = Harness::builder()
        .with_size(egui::vec2(1600.0, 1000.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(move |_| EffectcraftApp::new(s));
    h.run_steps(3);
    let handle = format!("viewer.handle.{n}.0");
    let eye = format!("timeline.layer.{n}.video");
    assert!(h.state().auto.find(&handle).is_some(), "a shown null has handles");
    // The eye is there for a null and turns its video off.
    let at = rect(&h, &eye).center();
    click(&mut h, at);
    assert!(!h.state().session.active_comp().unwrap().layer(LayerId(n)).unwrap().switches.video);
    h.run_steps(2);
    assert!(h.state().auto.find(&handle).is_none(), "a hidden null has no handles");
    // A click on its box doesn't pick it.
    h.state_mut().session.execute("edit.deselectAll", json!({})).unwrap();
    h.run_steps(40); // A new click, not a double-click.
    let centre = screen(&h, [320.0, 180.0]);
    click(&mut h, centre);
    assert!(h.state().session.state.selected_layers.is_empty());
    // The eye back on: selectable again, with its handles.
    h.run_steps(40);
    let at = rect(&h, &eye).center();
    click(&mut h, at);
    assert!(h.state().session.active_comp().unwrap().layer(LayerId(n)).unwrap().switches.video);
    h.run_steps(40);
    click(&mut h, centre);
    assert_eq!(h.state().session.state.selected_layers, vec![LayerId(n)]);
    h.run_steps(2);
    assert!(h.state().auto.find(&handle).is_some(), "handles back with the eye on");
}

/// #1642: a null stays visible after deselection, without selection handles.
#[test]
fn unselected_null_keeps_its_outline() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Nulls", "width": 640, "height": 360, "duration": 4})).unwrap();
    let n = s.execute("layer.newNull", json!({})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.select", json!({"layers": [n]})).unwrap();
    let mut h = Harness::builder()
        .with_size(egui::vec2(1600.0, 1000.0))
        .with_context_setup(effectcraft_ui_egui::framework::install_headless)
        .build_eframe(move |_| EffectcraftApp::new(s));
    h.run_steps(3);
    // Use the selected box's actual geometry, so transformed nulls use the same outline.
    let corners: Vec<Pos2> = (0..4).map(|i| rect(&h, &format!("viewer.handle.{n}.{i}")).center()).collect();
    fn count(shape: &egui::Shape, corners: &[Pos2]) -> usize {
        match shape {
            egui::Shape::Path(p) => usize::from(p.closed && p.points == corners),
            egui::Shape::Vec(v) => v.iter().map(|s| count(s, corners)).sum(),
            _ => 0,
        }
    }
    let outlines = |h: &Harness<'_, EffectcraftApp>| h.output().shapes.iter().map(|s| count(&s.shape, &corners)).sum::<usize>();
    assert_eq!(outlines(&h), 1, "one selected outline");
    h.state_mut().session.execute("edit.deselectAll", json!({})).unwrap();
    h.run_steps(3);
    assert_eq!(outlines(&h), 1, "deselection keeps the null visible");
    assert!(h.state().auto.find(&format!("viewer.handle.{n}.0")).is_none());
    assert!(h.state().auto.find(&format!("viewer.anchor.{n}")).is_none());
    h.state_mut().ui.viewer.show_layer_controls = false;
    h.run_steps(2);
    assert_eq!(outlines(&h), 0, "Show Layer Controls hides the outline");
    h.state_mut().ui.viewer.show_layer_controls = true;
    h.state_mut().session.execute("layer.setSwitch", json!({"layers": [n], "switch": "video", "value": false})).unwrap();
    h.run_steps(2);
    assert_eq!(outlines(&h), 0, "the Video switch hides an unselected null too");
    h.state_mut().session.execute("layer.setSwitch", json!({"layers": [n], "switch": "video", "value": true})).unwrap();
    h.run_steps(2);
    assert_eq!(outlines(&h), 1, "the Video switch restores the outline");
    // Solo scope matches picking: a soloed AV layer hides unsoloed nulls, even outside its range.
    let solid = h.state_mut().session.execute("layer.newSolid", json!({"name": "Solo", "color": "#406080", "width": 40, "height": 40})).unwrap()["layer"]
        .as_u64()
        .unwrap();
    h.state_mut().session.execute("layer.setSwitch", json!({"layers": [solid], "switch": "solo", "value": true})).unwrap();
    h.state_mut().session.execute("edit.deselectAll", json!({})).unwrap();
    h.run_steps(3);
    assert_eq!(outlines(&h), 0, "an unsoloed null follows solo scope");
    let cid = h.state().session.active_comp_id().unwrap();
    std::sync::Arc::make_mut(&mut h.state_mut().session.project).comp_mut(cid).unwrap().layer_mut(LayerId(solid)).unwrap().out_point =
        effectcraft_engine::time::Tick::ZERO;
    h.run_steps(2);
    assert_eq!(outlines(&h), 0, "an inactive soloed layer still sets solo scope");
    h.state_mut().session.execute("layer.setSwitch", json!({"layers": [n], "switch": "solo", "value": true})).unwrap();
    h.run_steps(2);
    assert_eq!(outlines(&h), 1, "a soloed null keeps its outline");
}

/// #2860: the snap feedback of a Shift-dragged handle shows what the handle took: nothing for a
/// correction out of its reach, only the line it reached when two are near. A plain drag still
/// shows its snap.
#[test]
fn a_handle_drag_only_shows_the_snap_it_took() {
    let mut h = harness();
    h.state_mut().session.execute("view.snapping", json!({"value": true})).unwrap();
    let box_id = h.state().session.active_comp().unwrap().layers[0].id;
    // The handle's lever from the anchor point: 2 px in x, 70 px in y, with its corner at (320, 100).
    for (path, value) in [("transform/anchor", json!([78, 10, 0])), ("transform/position", json!([318, 30, 0]))] {
        h.state_mut().session.execute("prop.set", json!({"layer": box_id.0, "path": path, "value": value})).unwrap();
    }
    h.state_mut().session.execute("layer.select", json!({"layers": [box_id.0]})).unwrap();
    h.run_steps(2);
    // The feedback's line segments: the cross where the handle landed, and any snapped line.
    fn segments(h: &Harness<'_, EffectcraftApp>) -> Vec<[Pos2; 2]> {
        fn walk(s: &egui::Shape, out: &mut Vec<[Pos2; 2]>) {
            match s {
                egui::Shape::Vec(v) => v.iter().for_each(|s| walk(s, out)),
                egui::Shape::LineSegment { points, stroke } if stroke.color == egui::Color32::from_rgb(0xff, 0xd2, 0x3c) => out.push(*points),
                _ => {}
            }
        }
        let mut out = vec![];
        h.output().shapes.iter().for_each(|c| walk(&c.shape, &mut out));
        out
    }
    let move_to = |h: &mut Harness<'_, EffectcraftApp>, p: Pos2| {
        h.input_mut().events.push(Event::PointerMoved(p));
        h.step();
    };
    let shift = egui::Modifiers::SHIFT;
    let corner = rect(&h, &format!("viewer.handle.{}.2", box_id.0)).center();
    h.input_mut().events.push(Event::ModifiersChanged(shift));
    h.input_mut().events.push(Event::PointerMoved(corner));
    h.input_mut().events.push(Event::PointerButton { pos: corner, button: egui::PointerButton::Primary, pressed: true, modifiers: shift });
    h.step();
    // Near the comp's centre line in x, whose correction would throw the handle along y.
    let p = screen(&h, [320.0, 115.0]);
    move_to(&mut h, p);
    assert!(segments(&h).is_empty(), "the handle didn't snap: {:?}", segments(&h));
    // Near the centre line in y too, which it can reach: that line shows, the other doesn't.
    let p = screen(&h, [320.0, 178.0]);
    move_to(&mut h, p);
    let shown = segments(&h);
    let y = screen(&h, [0.0, 180.0]).y;
    let x = screen(&h, [320.0, 0.0]).x;
    assert!(shown.iter().any(|[a, b]| (a.y - y).abs() < 0.5 && (b.y - y).abs() < 0.5), "the line it reached: {shown:?}");
    assert!(!shown.iter().any(|[a, b]| (a.x - x).abs() < 0.5 && (b.x - x).abs() < 0.5), "not the other: {shown:?}");
    h.input_mut().events.push(Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed: false, modifiers: shift });
    h.run_steps(2);
    h.input_mut().events.push(Event::ModifiersChanged(Default::default()));
    h.step();
    // Without Shift the handle takes the correction, and the feedback stays.
    let corner = rect(&h, &format!("viewer.handle.{}.2", box_id.0)).center();
    h.input_mut().events.push(Event::PointerMoved(corner));
    h.input_mut().events.push(Event::PointerButton { pos: corner, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() });
    h.step();
    let p = screen(&h, [321.0, 250.0]);
    move_to(&mut h, p);
    let shown = segments(&h);
    assert!(shown.iter().any(|[a, b]| (a.x - x).abs() < 0.5 && (b.x - x).abs() < 0.5), "{shown:?}");
    h.input_mut().events.push(Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed: false, modifiers: Default::default() });
    h.run_steps(2);
}
