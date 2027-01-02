//! Headless checks for the M13.5 long-tail UI: horizontal scrolling of the Timeline outline and
//! Project panel columns (egui_kittest, UI logic only).

use effectcraft_engine::Session;
use effectcraft_ui_egui::EffectcraftApp;
use egui::{Event, Pos2, Rect, pos2, vec2};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use serde_json::json;

fn harness(w: f32) -> Harness<'static, EffectcraftApp> {
    harness_at(vec2(w, 900.0))
}

fn harness_at(size: egui::Vec2) -> Harness<'static, EffectcraftApp> {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Tail", "width": 640, "height": 360, "duration": 4})).unwrap();
    s.execute("layer.newSolid", json!({"name": "Plate", "color": "#406080", "width": 640, "height": 360})).unwrap();
    let mut h =
        Harness::builder().with_size(size).with_context_setup(effectcraft_ui_egui::framework::install_headless).build_eframe(|_| EffectcraftApp::new(s));
    h.run_steps(3);
    h
}

fn rect(h: &Harness<'_, EffectcraftApp>, id: &str) -> Rect {
    let e = h.state().auto.find(id).unwrap_or_else(|| panic!("no {id}"));
    Rect::from_min_size(pos2(e.rect[0], e.rect[1]), vec2(e.rect[2], e.rect[3]))
}

pub(crate) fn drag(h: &mut Harness<'_, EffectcraftApp>, from: Pos2, to: Pos2) {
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

/// One drag through `path`: pressed at its first point, moved to each next one in steps,
/// released at its last.
fn drag_path(h: &mut Harness<'_, EffectcraftApp>, path: &[Pos2]) {
    h.input_mut().events.push(Event::PointerMoved(path[0]));
    h.input_mut().events.push(Event::PointerButton { pos: path[0], button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() });
    h.step();
    for leg in path.windows(2) {
        for i in 1..=8 {
            h.input_mut().events.push(Event::PointerMoved(leg[0] + (leg[1] - leg[0]) * (i as f32 / 8.0)));
            h.step();
        }
    }
    let end = path[path.len() - 1];
    h.input_mut().events.push(Event::PointerButton { pos: end, button: egui::PointerButton::Primary, pressed: false, modifiers: Default::default() });
    h.run_steps(2);
}

/// Presses and releases `key` with no modifier.
fn press_key(h: &mut Harness<'_, EffectcraftApp>, key: egui::Key) {
    for pressed in [true, false] {
        h.input_mut().events.push(Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: Default::default() });
        h.step();
    }
    h.run_steps(2);
}

#[test]
fn timeline_outline_columns_scroll_horizontally() {
    let mut h = harness(1100.0);
    // Every column on: wider than the outline pane.
    let ctx = h.ctx.clone();
    for c in ["keys", "comment", "modes", "parent", "in", "out", "duration", "stretch"] {
        effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "timeline.column", json!({"column": c, "visible": true})).unwrap();
    }
    h.run_steps(3);
    let bar = rect(&h, "timeline.outlineScroll");
    let name0 = rect(&h, "timeline.header.name").min.x;
    assert_eq!(h.state().ui.timeline.outline_scroll, 0.0);
    drag(&mut h, pos2(bar.min.x + 8.0, bar.center().y), pos2(bar.max.x + 50.0, bar.center().y));
    h.run_steps(2);
    let s = h.state().ui.timeline.outline_scroll;
    assert!(s > 50.0, "{s}");
    let name1 = rect(&h, "timeline.header.name").min.x;
    assert!((name0 - name1 - s).abs() < 1.0, "the columns moved by the scroll: {name0} → {name1} ({s})");
    // The scroll is clamped to the overflow and resets when the columns fit again.
    for c in ["keys", "comment", "modes", "parent", "in", "out", "duration", "stretch"] {
        effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "timeline.column", json!({"column": c, "visible": false})).unwrap();
    }
    h.run_steps(3);
    assert_eq!(h.state().ui.timeline.outline_scroll, 0.0);
    assert!(h.state().auto.find("timeline.outlineScroll").is_none());
}

#[test]
fn timeline_outline_splitter_resizes_the_graph_and_saves_the_width() {
    use egui::accesskit::Role;
    use egui_kittest::kittest::{NodeT, Queryable};

    let mut h = harness(1400.0);
    h.state_mut().session.prefs.general.language = "en".into();
    h.run_steps(3);
    let label = "Timeline outline width";
    let before = rect(&h, "timeline.ruler");
    h.get_by_role_and_label(Role::Splitter, label).focus();
    h.run_steps(3);
    h.key_press(egui::Key::ArrowLeft);
    h.run_steps(3);
    let after_key = rect(&h, "timeline.ruler");
    assert!(after_key.min.x < before.min.x);
    assert_eq!(after_key.max.x, before.max.x);
    assert_eq!(h.ctx.memory(|m| m.focused()), Some(egui::Id::unique("timeline-outline-splitter")));

    let handle = rect(&h, "timeline.outlineSplitter").center();
    drag(&mut h, handle, handle + vec2(60.0, 0.0));
    assert!(rect(&h, "timeline.ruler").min.x > after_key.min.x);
    let saved = h.state().ui.timeline.outline_width.unwrap();
    assert_eq!(h.get_by_role_and_label(Role::Splitter, label).accesskit_node().numeric_value(), Some(f64::from(saved)));
    let serialized = serde_json::to_value(&h.state().ui.timeline).unwrap();
    let restored: effectcraft_ui_egui::state::TimelineState = serde_json::from_value(serialized).unwrap();
    assert_eq!(restored.outline_width, Some(saved));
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

fn styles(h: &mut Harness<'_, EffectcraftApp>) -> Vec<String> {
    let v = h.state_mut().session.execute("layer.style.list", json!({})).unwrap();
    v["styles"].as_array().unwrap().iter().map(|s| s["style"].as_str().unwrap().to_string()).collect()
}

#[test]
fn layer_style_dialog_adds_previews_and_cancels() {
    let mut h = harness(1400.0);
    let lid = h.state().session.active_comp().unwrap().layers[0].id.0;
    h.state_mut().session.execute("layer.select", json!({"layers": [lid]})).unwrap();
    let ctx = h.ctx.clone();
    // Layer ▸ Layer Styles ▸ Drop Shadow (from the menu): adds the style and opens the dialog on it.
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "layer.style.dropShadow", json!({})).unwrap();
    h.run_steps(3);
    assert_eq!(h.state().dialog, Some(effectcraft_ui_egui::Dialog::LayerStyles));
    assert_eq!(styles(&mut h), ["dropShadow"]);
    assert!(h.state().auto.find("dialog.layerStyle.prop.dropShadow/distance").is_some(), "the style's controls are shown");
    // Live preview: the controls edit the real property (here through the same command).
    h.state_mut().session.execute("prop.set", json!({"layer": lid, "path": "layerStyles/dropShadow/distance", "value": 25, "merge": "x"})).unwrap();
    // Pick Stroke in the list (its page: not applied), then Cancel: everything done in the
    // dialog is rolled back. (Dialog buttons are driven through the dialog's functions:
    // kittest pointer events don't reach Foreground areas here.)
    effectcraft_ui_egui::panels::layer_styles_dialog::select(h.state_mut(), "stroke");
    h.run_steps(2);
    assert_eq!(h.state().auto.find("dialog.layerStyle.page").unwrap().label, "stroke");
    assert!(h.state().auto.find("dialog.layerStyle.prop.dropShadow/distance").is_none());
    assert!(h.state().auto.find("dialog.layerStyle.cancel").is_some());
    effectcraft_ui_egui::panels::layer_styles_dialog::finish(h.state_mut(), false);
    h.run_steps(2);
    assert!(h.state().dialog.is_none());
    assert!(styles(&mut h).is_empty(), "Cancel removes the style added from the menu");
    // Layer Style Options… on Stroke, add it (the list check box runs layer.style.add), OK keeps it.
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "layer.style.options", json!({"style": "stroke"})).unwrap();
    h.run_steps(3);
    assert!(h.state().auto.find("dialog.layerStyle.prop.stroke/size").is_none(), "not applied yet");
    h.state_mut().session.execute("layer.style.add", json!({"style": "stroke"})).unwrap();
    h.run_steps(3);
    assert!(h.state().auto.find("dialog.layerStyle.prop.stroke/size").is_some(), "its controls appear");
    effectcraft_ui_egui::panels::layer_styles_dialog::finish(h.state_mut(), true);
    assert!(h.state().dialog.is_none());
    assert_eq!(styles(&mut h), ["stroke"]);
}

/// The Layer Style dialog on the solid, opened from Layer ▸ Layer Styles ▸ Drop Shadow (which
/// adds the style) at `scale` % UI Scale. Returns the layer.
fn open_drop_shadow(h: &mut Harness<'_, EffectcraftApp>, scale: u32) -> u64 {
    let lid = h.state().session.active_comp().unwrap().layers[0].id.0;
    h.state_mut().session.execute("layer.select", json!({"layers": [lid]})).unwrap();
    h.state_mut().set_pref("appearance.uiScale", json!(scale)).unwrap();
    h.run_steps(3);
    let ctx = h.ctx.clone();
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "layer.style.dropShadow", json!({})).unwrap();
    // (Its layout settles a few frames after it opens.)
    h.run_steps(5);
    lid
}

/// `id` whole: inside the window, and painted with none of it clipped away.
fn in_view(h: &Harness<'_, EffectcraftApp>, id: &str) -> Pos2 {
    let r = rect(h, id);
    // Craft paints the field frame as a group. Check the outer frame's clip,
    // since a selection inside it has its own, narrower text clip.
    let clip = h
        .output()
        .shapes
        .iter()
        .filter_map(|c| {
            let bounds = match &c.shape {
                egui::Shape::Rect(s) => s.rect,
                egui::Shape::Vec(_) => c.shape.visual_bounding_rect(),
                _ => return None,
            };
            r.expand(1.0).contains_rect(bounds).then_some((bounds.area(), c.clip_rect))
        })
        .max_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, clip)| clip);
    assert!(h.ctx.content_rect().contains_rect(r) && clip.is_some_and(|c| c.contains_rect(r)), "{id} is cut off: {r:?} in {clip:?}");
    r.center()
}

fn style_value(h: &mut Harness<'_, EffectcraftApp>, lid: u64, path: &str) -> f64 {
    h.state_mut().session.execute("prop.get", json!({"layer": lid, "path": format!("layerStyles/dropShadow/{path}")})).unwrap()["value"].as_f64().unwrap()
}

#[test]
fn layer_style_buttons_stay_in_view() {
    for scale in [100, 200] {
        for ok in [true, false] {
            let mut h = harness(1400.0);
            let lid = open_drop_shadow(&mut h, scale);
            let buttons = [in_view(&h, "dialog.layerStyle.ok"), in_view(&h, "dialog.layerStyle.cancel")];
            h.state_mut()
                .session
                .execute("prop.set", json!({"layer": lid, "path": "layerStyles/dropShadow/distance", "value": 40, "merge": "layer-style-dialog"}))
                .unwrap();
            h.run_steps(2);
            click(&mut h, buttons[if ok { 0 } else { 1 }]);
            let case = format!("{scale} %, {}", if ok { "OK" } else { "Cancel" });
            assert_eq!(h.state().dialog, None, "{case} closed the dialog");
            if ok {
                assert_eq!(style_value(&mut h, lid, "distance"), 40.0, "{case} kept the edit");
            }
        }
    }
}

/// The Layer Style sliders store what egui's `Slider::max_decimals` stored: a value the track sets is
/// rounded to the row's decimals (Opacity: whole percent), not wherever along the track the pointer fell.
#[test]
fn layer_style_slider_sets_values_at_the_rows_decimals() {
    let mut h = harness(1400.0);
    let lid = open_drop_shadow(&mut h, 100);
    let row = rect(&h, "dialog.layerStyle.prop.dropShadow/opacity");
    let track = h
        .query_all_by_role(egui::accesskit::Role::Slider)
        .filter(|n| n.accesskit_node().label().as_deref() == Some("Opacity"))
        .map(|n| n.rect())
        .find(|r| r.min.x > row.max.x && r.y_range().contains(row.center().y))
        .expect("the Opacity row's slider track");
    assert_eq!(style_value(&mut h, lid, "opacity"), 75.0);
    let mut seen = vec![];
    for f in [0.137, 0.4537, 0.711] {
        click(&mut h, pos2(track.min.x + track.width() * f, track.center().y));
        let v = style_value(&mut h, lid, "opacity");
        assert!(v.fract() == 0.0 && (v - 100.0 * f64::from(f)).abs() < 10.0, "a click {f} along the track {track:?} set {v}");
        seen.push(v);
    }
    drag(&mut h, pos2(track.min.x + track.width() * 0.2, track.center().y), pos2(track.min.x + track.width() * 0.6383, track.center().y));
    // The drag follows the pointer to where it ends; rounding only what the document gets must not stop it after its first move.
    let v = style_value(&mut h, lid, "opacity");
    assert!(v.fract() == 0.0 && (v - 63.83).abs() < 10.0, "a drag along the track to 0.6383 set {v} (after {seen:?})");
}

/// The accessible names inside the control `id` registered, of the nodes with `role`.
fn names_in(h: &Harness<'_, EffectcraftApp>, role: egui::accesskit::Role, id: &str) -> Vec<Option<String>> {
    let within = rect(h, id).expand(1.0);
    h.query_all_by_role(role).filter(|n| within.contains(n.rect().center())).map(|n| n.accesskit_node().label()).collect()
}

/// A slider's value field has its track's name, as egui's Slider labelled its value field by the slider: the Layer
/// Style Opacity field was "Opacity".
#[test]
fn layer_style_slider_value_field_is_named_like_its_track() {
    use egui::accesskit::Role;
    let mut h = harness(1400.0);
    open_drop_shadow(&mut h, 100);
    let id = "dialog.layerStyle.value.dropShadow/opacity";
    assert_eq!(names_in(&h, Role::Slider, id), [Some("Opacity".to_owned())], "the Opacity track");
    assert_eq!(names_in(&h, Role::SpinButton, id), [Some("Opacity".to_owned())], "the Opacity value field");
}

/// A unit is no name: the VR Comp Editor's Pan field is "Pan", like its track, not "°".
#[test]
fn vr_orientation_value_fields_are_named_like_their_tracks() {
    use egui::accesskit::Role;
    let mut h = harness(1400.0);
    h.state_mut().session.execute("comp.vr.createEnvironment", json!({"size": 64})).unwrap();
    let panel = effectcraft_ui_egui::dock::PanelKind::VrCompEditor;
    h.state_mut().show_panel(panel);
    h.state_mut().ui.maximized = Some(panel);
    h.run_steps(3);
    for name in ["Pan", "Tilt", "Roll"] {
        let id = format!("vrEditor.{}", name.to_lowercase());
        assert_eq!(names_in(&h, Role::Slider, &id), [Some(name.to_owned())], "the {name} track");
        assert_eq!(names_in(&h, Role::SpinButton, &id), [Some(name.to_owned())], "the {name} value field");
    }
}

/// The value texts of New Light's value fields (SpinButtons), top to bottom, with their centres: those between its Light
/// Type picker and its buttons, not the viewer's Adjust Exposure field the modal dialog covers.
fn spin_values(h: &Harness<'_, EffectcraftApp>) -> Vec<(String, Pos2)> {
    let (kind, ok) = (rect(h, "dialog.light.type"), rect(h, "dialog.light.ok"));
    let within = Rect::from_min_max(pos2(kind.min.x - 4.0, kind.max.y), pos2(ok.max.x, ok.min.y));
    let mut v: Vec<(String, Pos2)> = h
        .query_all_by_role(egui::accesskit::Role::SpinButton)
        .filter(|n| within.contains(n.rect().center()) && !n.accesskit_node().label().is_some_and(|l| l.starts_with("Adjust Exposure")))
        .map(|n| (n.accesskit_node().value().unwrap_or_default(), n.rect().center()))
        .collect();
    v.sort_by(|a, b| a.1.y.total_cmp(&b.1.y));
    v
}

/// New Light's percent fields keep the space their suffix has before the sign, as egui's DragValue wrote `" %"`:
/// "100 %", while the degree field (suffix `"°"`) stays against its number ("90°"). A typed number reads back the
/// same way once Tab commits it. Enter commits the typed value and accepts the dialog, as egui's DragValue gave the
/// keyboard up on Enter so that the same press reached OK: the new light has the typed intensity. Typing selects the
/// run first (Ctrl+A), as ui_new_primitive's `type_into` does.
#[test]
fn light_dialog_percent_fields_keep_the_space_before_the_sign() {
    let (mut h, _) = new_light();
    let texts = spin_values(&h).into_iter().map(|(t, _)| t).collect::<Vec<_>>();
    assert_eq!(texts, ["100 %", "90°", "50 %", "100 %", "0 px"], "Intensity, Cone Angle, Cone Feather, Shadow Darkness, Shadow Diffusion");
    type_into_intensity(&mut h, "75");
    press_key(&mut h, egui::Key::Tab);
    assert_eq!(spin_values(&h)[0].0, "75 %", "Intensity after typing 75 and Tab");
    let (mut h, before) = new_light();
    type_into_intensity(&mut h, "25");
    press_key(&mut h, egui::Key::Enter);
    assert_eq!(h.state().dialog, None, "Enter in Intensity accepted Light Settings");
    let layers = &h.state().session.active_comp().unwrap().layers;
    assert_eq!(layers.len(), before + 1, "OK made the light");
    let light = layers.iter().find(|l| l.props.prop("lightOptions/intensity").is_some()).expect("the new light").id.0;
    let value = h.state_mut().session.execute("prop.get", json!({"layer": light, "path": "lightOptions/intensity"})).unwrap()["value"].clone();
    assert_eq!(value.as_f64(), Some(25.0), "the light has the intensity typed before Enter: {value}");
}

/// A percent typed with its unit, with or without the space, reads back with the space ("60 %"). This is the port's own:
/// Craft's NumberField reads a typed unit, where egui's DragValue refused "60 %" and kept the value it had.
#[test]
fn light_dialog_percent_fields_read_a_typed_unit() {
    for (typed, read) in [("60 %", "60 %"), ("40%", "40 %")] {
        let (mut h, _) = new_light();
        type_into_intensity(&mut h, typed);
        press_key(&mut h, egui::Key::Tab);
        assert_eq!(spin_values(&h)[0].0, read, "Intensity after typing {typed:?} and Tab");
    }
}

/// One Escape in a New Light value field cancels the typing with the dialog, as egui's DragValue gave the keyboard up on
/// Escape and the dialog read the press as its Cancel: no light is made. So does an Escape in the field with nothing typed.
#[test]
fn escape_in_a_light_dialog_value_field_cancels_the_dialog() {
    for typed in [Some("75"), None] {
        let (mut h, before) = new_light();
        match typed {
            Some(typed) => type_into_intensity(&mut h, typed),
            None => {
                let at = spin_values(&h)[0].1;
                click(&mut h, at);
            }
        }
        press_key(&mut h, egui::Key::Escape);
        assert_eq!(h.state().dialog, None, "one Escape in Intensity ({typed:?} typed) cancelled Light Settings");
        assert_eq!(h.state().session.active_comp().unwrap().layers.len(), before, "Cancel made no light");
    }
}

/// Opens Layer ▸ New ▸ Light in a new window, with the comp's layer count before it.
fn new_light() -> (Harness<'static, EffectcraftApp>, usize) {
    let mut h = harness(1400.0);
    let ctx = h.ctx.clone();
    let before = h.state().session.active_comp().unwrap().layers.len();
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "layer.newLight", json!({})).unwrap();
    h.run_steps(5);
    (h, before)
}

/// Clicks New Light's Intensity field, selects its text and types `typed`, without committing it.
fn type_into_intensity(h: &mut Harness<'_, EffectcraftApp>, typed: &str) {
    let at = spin_values(h)[0].1;
    click(h, at);
    for pressed in [true, false] {
        h.input_mut().events.push(Event::Key { key: egui::Key::A, physical_key: None, pressed, repeat: false, modifiers: egui::Modifiers::COMMAND });
    }
    h.step();
    h.input_mut().events.push(Event::Text(typed.into()));
    h.step();
}

/// #2057: Gradient Overlay's gradient has an Edit Gradient… button in the Layer Style dialog. It
/// opens the Gradient Editor on that property, and closing the editor goes back to the dialog.
#[test]
fn layer_style_gradient_opens_the_gradient_editor() {
    for ok in [true, false] {
        let mut h = harness(1400.0);
        let lid = h.state().session.active_comp().unwrap().layers[0].id.0;
        h.state_mut().session.execute("layer.select", json!({"layers": [lid]})).unwrap();
        let ctx = h.ctx.clone();
        effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "layer.style.gradientOverlay", json!({})).unwrap();
        h.run_steps(5);
        let edit = in_view(&h, "dialog.layerStyle.value.gradientOverlay/colors");
        click(&mut h, edit);
        assert_eq!(h.state().dialog, Some(effectcraft_ui_egui::Dialog::GradientEditor), "Edit Gradient… opened the editor");
        effectcraft_ui_egui::panels::gradient_editor::finish(h.state_mut(), ok, &ctx);
        h.run_steps(2);
        assert_eq!(h.state().dialog, Some(effectcraft_ui_egui::Dialog::LayerStyles), "closing the editor (OK {ok}) went back to the dialog");
        // The dialog closes as before once the editor is gone.
        effectcraft_ui_egui::panels::layer_styles_dialog::finish(h.state_mut(), true);
        h.run_steps(2);
        assert_eq!(h.state().dialog, None);
    }
}

/// #1062: with the buttons kept at the bottom, the style's controls still scroll both ways, so
/// every one of them can be reached in the smallest window (960×600) at 200 % UI Scale, and in a
/// dialog opened in a large window that then narrows: here Noise, near the end of Drop Shadow,
/// is scrolled to, seen whole and dragged.
#[test]
fn layer_style_controls_stay_reachable_in_a_small_window() {
    for narrowed in [false, true] {
        let mut h = harness_at(if narrowed { vec2(1600.0, 1000.0) } else { vec2(960.0, 600.0) });
        let lid = open_drop_shadow(&mut h, if narrowed { 100 } else { 200 });
        if narrowed {
            h.set_size(vec2(960.0, 600.0));
            h.state_mut().set_pref("appearance.uiScale", json!(200)).unwrap();
            h.run_steps(5);
        }
        // Scroll the controls (under their heading) to their far end, both ways.
        let over = rect(&h, "dialog.layerStyle.page").left_bottom() + vec2(10.0, 16.0);
        h.input_mut().events.push(Event::PointerMoved(over));
        h.input_mut().events.push(Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: vec2(-2000.0, -2000.0),
            modifiers: Default::default(),
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Wheel,
        });
        h.run_steps(5);
        let at = in_view(&h, "dialog.layerStyle.value.dropShadow/noise");
        let slider = rect(&h, "dialog.layerStyle.value.dropShadow/noise").left_center();
        drag(&mut h, slider + vec2(8.0, 0.0), slider + vec2(60.0, 0.0));
        assert!(style_value(&mut h, lid, "noise") > 0.0, "narrowed {narrowed}: Noise was dragged (at {at:?})");
        assert_eq!(h.state().dialog, Some(effectcraft_ui_egui::Dialog::LayerStyles));
    }
}

fn drop_shadow_angle(h: &Harness<'_, EffectcraftApp>) -> (bool, Option<f64>, String) {
    use egui::accesskit::Role;
    use egui_kittest::kittest::{NodeT, Queryable};

    let r = rect(h, "dialog.layerStyle.value.dropShadow/angle").expand(1.0);
    let node = h
        .query_all_by_role(Role::SpinButton)
        .find(|n| n.accesskit_node().bounding_box().is_some_and(|b| r.contains(pos2((b.x0 + b.x1) as f32 / 2.0, (b.y0 + b.y1) as f32 / 2.0))))
        .expect("the Angle control");
    let a = node.accesskit_node();
    (a.is_disabled(), a.numeric_value(), a.description().unwrap_or_default().to_string())
}

#[test]
fn layer_style_angle_says_when_global_light_sets_it() {
    let mut h = harness(1400.0);
    h.state_mut().session.prefs.general.language = "en".into();
    let lid = open_drop_shadow(&mut h, 100);
    let set = |h: &mut Harness<'_, EffectcraftApp>, path: &str, value: serde_json::Value| {
        h.state_mut().session.execute("prop.set", json!({"layer": lid, "path": format!("layerStyles/dropShadow/{path}"), "value": value})).unwrap();
        h.run_steps(3);
    };
    set(&mut h, "angle", json!(45));
    let (disabled, value, _) = drop_shadow_angle(&h);
    assert!(!disabled && value == Some(45.0), "a new style's own Angle: {disabled} {value:?}");

    set(&mut h, "useGlobalLight", json!(true));
    let (disabled, value, why) = drop_shadow_angle(&h);
    assert!(disabled, "Global Light sets the Angle");
    assert_eq!(value, Some(120.0), "the global angle is shown");
    assert!(why.contains("Global Light"), "{why}");
    let at = in_view(&h, "dialog.layerStyle.value.dropShadow/angle");
    drag(&mut h, at, at + vec2(60.0, 0.0));
    assert_eq!(style_value(&mut h, lid, "angle"), 45.0, "dragging it changes nothing");

    set(&mut h, "useGlobalLight", json!(false));
    let (disabled, value, _) = drop_shadow_angle(&h);
    assert!(!disabled && value == Some(45.0), "the own Angle is back: {disabled} {value:?}");
}

#[test]
fn layer_style_angle_follows_expressions_on_global_light() {
    use effectcraft_engine::keyframe::Value;
    use effectcraft_engine::project::{Layer, Property};
    use effectcraft_engine::render::{EvalCtx, ExprHost};

    struct Literal;
    impl ExprHost for Literal {
        fn eval(&self, _: &EvalCtx<'_>, _: &Layer, prop: &Property, value: &Value) -> Result<Value, String> {
            let text = &prop.expr.as_ref().ok_or("no expression")?.text;
            let json = serde_json::from_str(text).map_err(|e| e.to_string())?;
            value.coerce_json(&json).ok_or_else(|| text.clone())
        }
    }

    let mut h = harness(1400.0);
    h.state_mut().session.prefs.general.language = "en".into();
    let lid = open_drop_shadow(&mut h, 100);
    h.state_mut().session.expr = Some(std::sync::Arc::new(Literal));
    let run = |h: &mut Harness<'_, EffectcraftApp>, command: &str, path: &str, key: &str, value: serde_json::Value| {
        h.state_mut().session.execute(command, json!({"layer": lid, "path": format!("layerStyles/{path}"), key: value})).unwrap();
        h.run_steps(3);
    };
    run(&mut h, "prop.set", "dropShadow/angle", "value", json!(45));

    run(&mut h, "prop.setExpression", "dropShadow/useGlobalLight", "expression", json!("true"));
    assert!(drop_shadow_switch_checked(&h), "the expression turns Use Global Light on, and its box shows it");
    run(&mut h, "prop.setExpression", "blendingOptions/globalLightAngle", "expression", json!("70"));
    let (disabled, value, _) = drop_shadow_angle(&h);
    assert!(disabled && value == Some(70.0), "the expressions link the Angle and set it: {disabled} {value:?}");

    run(&mut h, "prop.set", "dropShadow/useGlobalLight", "value", json!(true));
    run(&mut h, "prop.setExpression", "dropShadow/useGlobalLight", "expression", json!("false"));
    let (disabled, value, _) = drop_shadow_angle(&h);
    assert!(!disabled && value == Some(45.0), "the expression unlinks the Angle: {disabled} {value:?}");
    assert!(!drop_shadow_switch_checked(&h), "and its box is unchecked");
}

/// Whether the Use Global Light check box of Drop Shadow is checked.
fn drop_shadow_switch_checked(h: &Harness<'_, EffectcraftApp>) -> bool {
    use egui::accesskit::{Role, Toggled};
    use egui_kittest::kittest::{NodeT, Queryable};

    let r = rect(h, "dialog.layerStyle.value.dropShadow/useGlobalLight").expand(1.0);
    let node = h
        .query_all_by_role(Role::CheckBox)
        .find(|n| n.accesskit_node().bounding_box().is_some_and(|b| r.contains(pos2((b.x0 + b.x1) as f32 / 2.0, (b.y0 + b.y1) as f32 / 2.0))))
        .expect("the Use Global Light check box");
    matches!(node.accesskit_node().toggled(), Some(Toggled::True))
}

/// The colour of a layer style's row is read from its colour well, even though the row names it.
#[test]
fn layer_style_colour_well_says_its_colour() {
    use egui::accesskit::Role;
    use egui_kittest::kittest::{NodeT, Queryable};

    let mut h = harness(1400.0);
    h.state_mut().session.prefs.general.language = "en".into();
    open_drop_shadow(&mut h, 100);
    let r = rect(&h, "dialog.layerStyle.value.dropShadow/color").expand(1.0);
    let value = h
        .query_all_by_role(Role::ColorWell)
        .find(|n| n.accesskit_node().bounding_box().is_some_and(|b| r.contains(pos2((b.x0 + b.x1) as f32 / 2.0, (b.y0 + b.y1) as f32 / 2.0))))
        .expect("the Color well")
        .accesskit_node()
        .value();
    assert!(value.as_deref().is_some_and(|v| v.len() == 7 && v.starts_with('#')), "the colour is read from the well: {value:?}");
}

fn style_number(h: &mut Harness<'_, EffectcraftApp>, lid: u64, path: &str) -> f64 {
    h.state_mut().session.execute("prop.get", json!({"layer": lid, "path": format!("layerStyles/{path}")})).unwrap()["value"].as_f64().unwrap()
}

/// The Timeline's linked Angle is disabled, as the dialog's is: dragging its degrees or its
/// revolutions changes neither the hidden own Angle nor the Global Light. Unlinked, the same drags
/// change the own Angle, so they do reach it.
#[test]
fn timeline_linked_angle_ignores_drags() {
    let mut h = harness(1400.0);
    h.state_mut().session.prefs.general.language = "en".into();
    let (lid, [styles, drop_group, angle]) = {
        let s = &mut h.state_mut().session;
        let l = s.active_comp().unwrap().layers[0].id.0;
        s.execute("layer.style.add", json!({"layers": [l], "style": "dropShadow"})).unwrap();
        s.execute("prop.set", json!({"layer": l, "path": "layerStyles/dropShadow/angle", "value": 45})).unwrap();
        let comp = s.active_comp().unwrap();
        let ls = comp.layers[0].layer_styles().unwrap();
        let ds = ls.sub("dropShadow").unwrap();
        (l, [ls.uid, ds.uid, ds.get("angle").unwrap().uid])
    };
    h.state_mut().ui.timeline.open_layers.insert(lid);
    h.state_mut().ui.timeline.open_groups.insert(styles);
    h.state_mut().ui.timeline.open_groups.insert(drop_group);
    h.run_steps(3);
    let deg = |h: &Harness<'_, EffectcraftApp>| rect(h, &format!("timeline.prop.{angle}.value")).center();
    let rev = |h: &Harness<'_, EffectcraftApp>| rect(h, &format!("timeline.prop.{angle}.revolutions")).center();

    let from = deg(&h);
    drag(&mut h, from, from + vec2(40.0, 0.0));
    let unlinked = style_number(&mut h, lid, "dropShadow/angle");
    assert!(unlinked != 45.0, "unlinked, the Angle drags: {unlinked}");

    h.state_mut().session.execute("prop.set", json!({"layer": lid, "path": "layerStyles/dropShadow/angle", "value": 45})).unwrap();
    h.state_mut().session.execute("prop.set", json!({"layer": lid, "path": "layerStyles/dropShadow/useGlobalLight", "value": true})).unwrap();
    h.run_steps(3);
    let global = style_number(&mut h, lid, "blendingOptions/globalLightAngle");
    let from = deg(&h);
    drag(&mut h, from, from + vec2(40.0, 0.0));
    let from = rev(&h);
    drag(&mut h, from, from + vec2(40.0, 0.0));
    assert_eq!(style_number(&mut h, lid, "dropShadow/angle"), 45.0, "linked, the own Angle does not drag");
    assert_eq!(style_number(&mut h, lid, "blendingOptions/globalLightAngle"), global, "nor does the Global Light");
}

/// #1389: on a layer with no styles, Blending Options shows its controls instead of an empty
/// page. Opening the dialog adds nothing; the first change creates the Layer Styles group, and
/// the group and the whole drag are one undo step.
#[test]
fn layer_style_blending_options_edit_a_layer_without_styles() {
    let mut h = harness(1400.0);
    let lid = h.state().session.active_comp().unwrap().layers[0].id.0;
    h.state_mut().session.execute("layer.select", json!({"layers": [lid]})).unwrap();
    let ctx = h.ctx.clone();
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "layer.style.options", json!({})).unwrap();
    h.run_steps(5);
    let has_group = |h: &Harness<'_, EffectcraftApp>| h.state().session.active_comp().unwrap().layers[0].layer_styles().is_some();
    let undo = h.state().session.history.undo.len();
    assert_eq!(h.state().auto.find("dialog.layerStyle.page").unwrap().label, "blendingOptions");
    let fill = "dialog.layerStyle.value.blendingOptions/advancedBlending/fillOpacity";
    assert!(h.state().auto.find("dialog.layerStyle.value.blendingOptions/globalLightAngle").is_some(), "Global Light is shown");
    let at = in_view(&h, fill);
    assert!(!has_group(&h), "opening the page adds nothing");
    drag(&mut h, at, at - vec2(40.0, 0.0));
    let v =
        h.state_mut().session.execute("prop.get", json!({"layer": lid, "path": "layerStyles/blendingOptions/advancedBlending/fillOpacity"})).unwrap()["value"]
            .as_f64()
            .unwrap();
    assert!(v < 100.0, "Fill Opacity was dragged: {v}");
    assert!(styles(&mut h).is_empty(), "no style was added");
    assert_eq!(h.state().session.history.undo.len(), undo + 1, "the group and the drag are one undo step");
    assert_eq!(h.state().dialog, Some(effectcraft_ui_egui::Dialog::LayerStyles));
    effectcraft_ui_egui::panels::layer_styles_dialog::finish(h.state_mut(), true);
    h.state_mut().session.execute("edit.undo", json!({})).unwrap();
    assert!(!has_group(&h), "one undo removes the group");
}

#[test]
fn layer_style_dialog_moves_by_its_title() {
    let mut h = harness(1400.0);
    let lid = h.state().session.active_comp().unwrap().layers[0].id.0;
    h.state_mut().session.execute("layer.select", json!({"layers": [lid]})).unwrap();
    let ctx = h.ctx.clone();
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "layer.style.dropShadow", json!({})).unwrap();
    h.run_steps(3);
    let list0 = rect(&h, "dialog.layerStyle.list.blendingOptions");
    // The title row sits just above the style list.
    let grab = pos2(list0.center().x, list0.min.y - 20.0);
    drag(&mut h, grab, grab + vec2(-150.0, 60.0));
    h.run_steps(2);
    let list1 = rect(&h, "dialog.layerStyle.list.blendingOptions");
    assert!((list1.min - list0.min - vec2(-150.0, 60.0)).length() < 2.0, "the dialog followed the drag: {:?} → {:?}", list0.min, list1.min);
    assert_eq!(h.state().dialog, Some(effectcraft_ui_egui::Dialog::LayerStyles), "dragging does not close it");
}

#[test]
fn project_panel_columns_scroll_horizontally() {
    let mut h = harness(1400.0);
    let ui = &mut h.state_mut().ui;
    ui.project_columns = vec!["type".into(), "comment".into()];
    effectcraft_ui_egui::panels::project::set_column_width(ui, "type", Some(1400.0)).unwrap();
    h.run_steps(3);
    let bar = rect(&h, "project.hscroll");
    assert!(h.state().auto.find("project.sort.comment").is_none(), "Comment starts outside the visible panel");
    let name0 = rect(&h, "project.sort.name").min.x;
    drag(&mut h, pos2(bar.min.x + 4.0, bar.center().y), pos2(bar.max.x + 40.0, bar.center().y));
    h.run_steps(2);
    let s = h.state().ui.project_hscroll;
    assert!(s > 20.0, "{s}");
    assert!(rect(&h, "project.sort.comment").intersect(rect(&h, "project.columns")).is_positive(), "scrolling brings Comment into view");
    assert_eq!(rect(&h, "project.sort.name").min.x, name0, "Name stays frozen");
}

#[test]
fn tab_reveals_and_enter_sorts_an_offscreen_project_column() {
    let mut h = harness(1100.0);
    let app = h.state_mut();
    app.session.prefs.general.language = "en".into();
    app.ui.project_columns = vec!["type".into(), "comment".into()];
    effectcraft_ui_egui::panels::project::set_column_width(&mut app.ui, "type", Some(1400.0)).unwrap();
    h.run_steps(3);
    assert!(h.state().auto.find("project.sort.comment").is_none());
    assert_eq!(h.get_by_label("Sort by Comment").accesskit_node().role(), egui::accesskit::Role::Button);

    h.get_by_label("Sort by Type").focus();
    h.run_steps(2);
    assert!(h.get_by_label("Sort by Type").is_focused());
    assert!(h.state().auto.find("project.sort.comment").is_none());
    press_key(&mut h, egui::Key::Tab);
    assert!(h.get_by_label("Sort by Comment").is_focused());
    assert!(h.state().ui.project_hscroll > 0.0);
    assert!(rect(&h, "project.sort.comment").intersect(rect(&h, "project.columns")).is_positive());

    press_key(&mut h, egui::Key::Enter);
    assert_eq!(h.state().ui.project_sort, "comment");
    assert!(h.get_by_label("Sort by Comment, ascending").is_focused());
}

/// Hovering an icon-only Timeline column header explains it, and the header's own right-click
/// column menu still opens under the icon.
#[test]
fn timeline_header_icons_explain_themselves_on_hover() {
    use egui_kittest::kittest::Queryable;
    let mut h = harness(1400.0);
    // English whatever the system language: the menu item checked below is translated.
    h.state_mut().session.prefs.general.language = "en".into();
    h.run_steps(3);
    for (id, tip) in [
        ("timeline.header.av.solo", "Solo: while any layer is soloed, only the soloed layers render"),
        ("timeline.header.av.video", "Video: shows or hides the layer's picture in the composition"),
        ("timeline.header.switches.shy", "Shy: the layer leaves the Timeline while Hide Shy Layers is on"),
        ("timeline.header.switches.threeD", "3D Layer: the layer moves and turns in depth and reacts to cameras and lights"),
    ] {
        // The tooltip is a node of its own, next to any the widget's accessible text makes.
        let before = h.query_all_by_label(tip).count();
        let at = rect(&h, id).center();
        h.event(Event::PointerMoved(at));
        h.run_steps(60);
        assert!(h.query_all_by_label(tip).count() > before, "{id}: hovering shows {tip:?}");
        h.event(Event::PointerMoved(pos2(5.0, 5.0)));
        h.run_steps(5);
    }
    // The header's accessible node carries the text as its description (screen readers).
    {
        use egui_kittest::kittest::NodeT;
        let tip = "Solo: while any layer is soloed, only the soloed layers render";
        let described = h.query_all_by_label("Solo").any(|n| n.accesskit_node().description().as_deref() == Some(tip));
        assert!(described, "the Solo header's node describes it");
    }
    // A layer's own switch shows the same text.
    let lid = h.state().session.active_comp().unwrap().layers[0].id.0;
    let lock = "Lock: keeps the layer from being selected or changed";
    let before = h.query_all_by_label(lock).count();
    let at = rect(&h, &format!("timeline.layer.{lid}.lock")).center();
    h.event(Event::PointerMoved(at));
    h.run_steps(60);
    assert!(h.query_all_by_label(lock).count() > before, "the layer's Lock switch shows its text");
    // Right-click on an icon still opens the header's column menu.
    let at = rect(&h, "timeline.header.av.solo").center();
    h.event(Event::PointerMoved(at));
    h.step();
    for pressed in [true, false] {
        h.event(Event::PointerButton { pos: at, button: egui::PointerButton::Secondary, pressed, modifiers: Default::default() });
        h.step();
    }
    h.run_steps(3);
    assert!(h.query_by_label("Hide This").is_some(), "the column menu opens under a header icon");
}

/// #2747, #3685: dragging the Layer Name header's right edge widens the column and moves the
/// columns after it; a double-click on the edge gives it its default width again. Dragging a
/// header moves its column, and the rows' cells follow it.
#[test]
fn timeline_columns_resize_and_move_by_dragging_headers() {
    let mut h = harness(1400.0);
    let ctx = h.ctx.clone();
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "timeline.column", json!({"column": "in", "visible": true})).unwrap();
    h.run_steps(3);
    let name0 = rect(&h, "timeline.header.name");
    let next0 = rect(&h, "timeline.header.switches").min.x;
    let edge = rect(&h, "timeline.header.name.edge").center();
    drag(&mut h, edge, edge + vec2(80.0, 0.0));
    let name1 = rect(&h, "timeline.header.name");
    assert!(name1.width() > name0.width() + 40.0, "{name0:?} → {name1:?}");
    assert!(rect(&h, "timeline.header.switches").min.x > next0 + 40.0, "the next column moved right");
    // The name header's own click switches Layer Name / Source Name; one on the edge must not. Take
    // a point on the edge that is still over the name header, where the header's click would count.
    let source_name = h.state().ui.timeline.source_name;
    let edge_rect = rect(&h, "timeline.header.name.edge");
    let name_rect = rect(&h, "timeline.header.name");
    let edge = pos2(name_rect.max.x - 2.0, edge_rect.center().y);
    assert!(edge_rect.contains(edge) && name_rect.contains(edge), "{edge:?} is on the edge and on the header: {edge_rect:?} {name_rect:?}");
    click(&mut h, edge);
    assert_eq!(h.state().ui.timeline.source_name, source_name, "a click on the edge doesn't toggle Source Name");
    // A double-click, one press per step as the runtime takes them.
    h.input_mut().events.push(Event::PointerMoved(edge));
    for _ in 0..2 {
        h.input_mut().events.push(Event::PointerButton { pos: edge, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() });
        h.step();
        h.input_mut().events.push(Event::PointerButton { pos: edge, button: egui::PointerButton::Primary, pressed: false, modifiers: Default::default() });
    }
    h.run_steps(3);
    assert!(h.state().ui.timeline.column_widths.is_empty());
    assert!((rect(&h, "timeline.header.name").width() - name0.width()).abs() < 1.0);
    assert_eq!(h.state().ui.timeline.source_name, source_name, "the edge's clicks don't toggle Source Name");
    // A drag that takes the edge past the time graph and back: the column keeps following it.
    let edge = rect(&h, "timeline.header.name.edge").center();
    drag_path(&mut h, &[edge, pos2(1390.0, edge.y), edge + vec2(30.0, 0.0)]);
    let w = h.state().ui.timeline.column_widths["name"];
    assert!(w < name0.width() + 100.0, "the drag back narrowed the column again: {w}");
    // A drag far below the narrowest width and back to the start: the pointer's place gives the width.
    let edge = rect(&h, "timeline.header.name.edge").center();
    let shown = rect(&h, "timeline.header.name").width();
    drag_path(&mut h, &[edge, edge - vec2(shown - 20.0, 0.0), edge + vec2(20.0, 0.0)]);
    let back = h.state().ui.timeline.column_widths["name"];
    assert!((back - (shown + 20.0)).abs() < 3.0, "the edge follows the pointer after the minimum: {shown} → {back}");
    // Focused, the edge resizes the column with Left / Right Arrow. Assistive technology reads it
    // as a slider with the column's width and the keys that move it.
    let node = h.get_by_label("Resize the Layer Name column");
    let a = node.accesskit_node();
    assert_eq!(a.role(), egui::accesskit::Role::Slider);
    assert!(
        a.numeric_value().is_some_and(|v| v > 100.0) && a.description().is_some_and(|d| d.contains("arrow")),
        "{:?} {:?}",
        a.numeric_value(),
        a.description()
    );
    node.focus();
    h.run_steps(2);
    let w = h.state().ui.timeline.column_widths["name"];
    press_key(&mut h, egui::Key::ArrowRight);
    let keyed = h.state().ui.timeline.column_widths["name"];
    assert!(keyed > w, "Right Arrow widens the column: {w} → {keyed}");
    // A screen reader's own increase request moves it the same way, its decrease undoes it.
    h.get_by_label("Resize the Layer Name column").increment_accesskit();
    h.run_steps(2);
    let incremented = h.state().ui.timeline.column_widths["name"];
    assert!(incremented > keyed, "{keyed} → {incremented}");
    h.get_by_label("Resize the Layer Name column").decrement_accesskit();
    h.run_steps(2);
    assert_eq!(h.state().ui.timeline.column_widths["name"], keyed);
    // Enter on the focused edge gives the column its default width again.
    h.get_by_label("Resize the Layer Name column").focus();
    h.run_steps(2);
    press_key(&mut h, egui::Key::Enter);
    assert!(h.state().ui.timeline.column_widths.is_empty(), "Enter resets the width without a mouse");

    // Drag the In header onto the left half of the name header: In now sits before the name.
    let lid = h.state().session.active_comp().unwrap().layers[0].id.0;
    let from = rect(&h, "timeline.header.in").center();
    let name = rect(&h, "timeline.header.name");
    drag(&mut h, from, pos2(name.min.x + 10.0, name.center().y));
    h.run_steps(2);
    let hin = rect(&h, "timeline.header.in");
    assert!(hin.max.x <= rect(&h, "timeline.header.name").min.x + 1.0, "{hin:?}");
    let cell = rect(&h, &format!("timeline.layer.{lid}.in")).center().x;
    assert!(hin.min.x < cell && cell < hin.max.x, "the layer's In cell sits under its header");
}

#[test]
fn timeline_and_project_columns_move_with_the_focused_headers_arrow_keys() {
    let mut h = harness(1400.0);
    h.state_mut().ui.start_screen = false;
    h.state_mut().ui.project_name_w = Some(120.0);
    let ctx = h.ctx.clone();
    for (column, visible) in [("in", true), ("out", false), ("duration", true), ("comment", true)] {
        effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "timeline.column", json!({"column": column, "visible": visible})).unwrap();
    }
    h.run_steps(3);

    let header = h.get_by_label("In");
    assert_eq!(header.accesskit_node().role(), egui::accesskit::Role::ColumnHeader);
    assert!(header.accesskit_node().description().is_some_and(|description| description.contains("arrow keys")));
    header.focus();
    h.run_steps(2);
    press_key(&mut h, egui::Key::ArrowRight);
    assert!(rect(&h, "timeline.header.in").min.x > rect(&h, "timeline.header.duration").min.x, "In moves across the next shown column");
    assert!(h.get_by_label("In").is_focused());
    press_key(&mut h, egui::Key::ArrowLeft);
    assert!(rect(&h, "timeline.header.in").min.x < rect(&h, "timeline.header.duration").min.x, "the same focused header moves back");

    h.get_by_label("Layer Name").focus();
    h.run_steps(2);
    press_key(&mut h, egui::Key::ArrowRight);
    assert!(rect(&h, "timeline.header.name").min.x > rect(&h, "timeline.header.comment").min.x);
    assert!(h.get_by_label("Layer Name").is_focused());
    press_key(&mut h, egui::Key::ArrowLeft);
    assert!(rect(&h, "timeline.header.name").min.x < rect(&h, "timeline.header.comment").min.x);
    let name = rect(&h, "timeline.header.name").center();
    click(&mut h, name);
    assert!(h.state().ui.timeline.source_name, "clicking the same header still toggles Layer Name");
    assert_eq!(h.get_by_label("Source Name").accesskit_node().role(), egui::accesskit::Role::ColumnHeader);

    let header = h.get_by_label("Sort by Type");
    assert!(header.accesskit_node().description().is_some_and(|description| description.contains("arrow keys")));
    header.focus();
    h.run_steps(2);
    let sort = h.state().ui.project_sort.clone();
    press_key(&mut h, egui::Key::ArrowRight);
    assert_eq!(h.state().ui.project_columns[..2], ["size", "type"]);
    assert_eq!(h.state().ui.project_sort, sort, "moving a column does not sort the rows");
    assert!(h.get_by_label("Sort by Type").is_focused());
    press_key(&mut h, egui::Key::ArrowLeft);
    assert_eq!(h.state().ui.project_columns[..2], ["type", "size"]);
}

#[test]
fn timeline_previous_key_stays_clickable_when_its_column_follows_name() {
    use effectcraft_engine::time::Tick;

    let mut h = harness(1400.0);
    let ctx = h.ctx.clone();
    let layer = &h.state().session.active_comp().unwrap().layers[0];
    let (lid, opacity) = (layer.id.0, layer.props.prop("transform/opacity").unwrap().uid);
    h.state_mut().session.execute("layer.select", json!({"layers": [lid]})).unwrap();
    for (time, value) in [(0.0, 0), (1.0, 100)] {
        h.state_mut().session.execute("prop.addKey", json!({"layer": lid, "prop": opacity, "time": time, "value": value})).unwrap();
    }
    for column in ["comment", "switches", "modes", "parent"] {
        effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "timeline.column", json!({"column": column, "visible": false})).unwrap();
    }
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "timeline.reveal.opacity", json!({})).unwrap();

    for (column, switches) in [("keys", false), ("keys", true), ("av", false)] {
        effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "timeline.column", json!({"column": "keys", "visible": column == "keys"})).unwrap();
        effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "timeline.column", json!({"column": column, "visible": true})).unwrap();
        effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "timeline.column", json!({"column": "switches", "visible": switches})).unwrap();
        effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "timeline.moveColumn", json!({"column": column, "before": "comment"})).unwrap();
        h.state_mut().session.set_time(Tick::from_seconds_f64(1.0));
        h.run_steps(4);

        let name = rect(&h, "timeline.header.name");
        let header = rect(&h, &format!("timeline.header.{column}"));
        let toggle = rect(&h, &format!("timeline.prop.{opacity}.addKey"));
        let previous = toggle.center() - vec2(16.0, 0.0);
        let editor = rect(&h, &format!("timeline.prop.{opacity}.value"));
        let property_name = rect(&h, &format!("timeline.prop.{opacity}.name"));
        assert!(header.min.x >= name.max.x - 1.0 && previous.x > header.min.x && previous.x < header.max.x);
        assert!(editor.min.x > toggle.max.x, "{column}: the editor clears the navigator");
        assert!(property_name.max.x < previous.x, "{column}: the name target clears the navigator");

        click(&mut h, previous);
        assert_eq!(h.state().session.time(), Tick::ZERO, "{column}: previous key moves the playhead");
    }
}

#[test]
fn timeline_deep_shape_stopwatch_stays_inside_name_beside_keys() {
    use effectcraft_engine::project::LayerId;
    use effectcraft_engine::time::Tick;

    let mut h = harness(1400.0);
    let ctx = h.ctx.clone();
    let app = h.state_mut();
    let layer = app.session.execute("layer.newShape", json!({"kind": "none"})).unwrap()["layer"].as_u64().unwrap();
    let contents = app.session.active_comp().unwrap().layer(LayerId(layer)).unwrap().props.group("contents").unwrap().uid;
    app.ui.timeline.open_layers.insert(layer);
    app.ui.timeline.open_groups.insert(contents);
    let mut group = contents;
    for _ in 0..6 {
        group = app.session.execute("layer.addShapeItem", json!({"layer": layer, "group": group, "kind": "group"})).unwrap()["uid"].as_u64().unwrap();
        app.ui.timeline.open_groups.insert(group);
    }
    let shape = app.session.execute("layer.addShapeItem", json!({"layer": layer, "group": group, "kind": "rect"})).unwrap()["uid"].as_u64().unwrap();
    app.ui.timeline.open_groups.insert(shape);
    let props = &app.session.active_comp().unwrap().layer(LayerId(layer)).unwrap().props;
    let size = props.find_group(shape).unwrap().get("size").unwrap().uid;
    for (time, value) in [(0.0, [100, 100]), (1.0, [150, 150])] {
        app.session.execute("prop.addKey", json!({"layer": layer, "prop": size, "time": time, "value": value})).unwrap();
    }
    for (column, visible) in [("av", true), ("keys", true), ("comment", false), ("switches", false), ("modes", false), ("parent", false)] {
        effectcraft_ui_egui::menus::invoke(app, &ctx, "timeline.column", json!({"column": column, "visible": visible})).unwrap();
    }
    effectcraft_ui_egui::menus::invoke(app, &ctx, "timeline.moveColumn", json!({"column": "keys", "before": "comment"})).unwrap();
    effectcraft_ui_egui::menus::invoke(app, &ctx, "timeline.columnWidth", json!({"column": "name", "width": 120.0})).unwrap();
    app.session.set_time(Tick::from_seconds_f64(1.0));
    h.run_steps(4);

    let name = rect(&h, "timeline.header.name");
    let stopwatch = rect(&h, &format!("timeline.prop.{size}.stopwatch"));
    let toggle = rect(&h, &format!("timeline.prop.{size}.addKey"));
    assert!(stopwatch.min.x >= name.min.x && stopwatch.max.x <= name.max.x, "{stopwatch:?} must fit inside {name:?}");
    click(&mut h, toggle.center() - vec2(16.0, 0.0));
    assert_eq!(h.state().session.time(), Tick::ZERO, "the stopwatch does not take clicks on Previous Key");
}

#[test]
fn timeline_pick_whip_between_name_and_values_leaves_the_wide_editor_clickable() {
    let mut h = harness(1400.0);
    let ctx = h.ctx.clone();
    let layer = &h.state().session.active_comp().unwrap().layers[0];
    let (lid, position, opacity) = (layer.id.0, layer.props.prop("transform/position").unwrap().uid, layer.props.prop("transform/opacity").unwrap().uid);
    h.state_mut().session.execute("layer.select", json!({"layers": [lid]})).unwrap();
    h.state_mut().session.execute("layer.setSwitch", json!({"layer": lid, "switch": "threeD", "value": true})).unwrap();
    h.state_mut().session.execute("prop.set", json!({"layer": lid, "path": "transform/position", "value": [-10000.0, -10000.0, -10000.0]})).unwrap();
    for (column, visible) in [("in", true), ("comment", false), ("modes", false), ("switches", false), ("parent", true)] {
        effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "timeline.column", json!({"column": column, "visible": visible})).unwrap();
    }
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "timeline.moveColumn", json!({"column": "in", "before": "parent"})).unwrap();
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "timeline.reveal.position", json!({})).unwrap();
    h.run_steps(4);

    let whip = rect(&h, &format!("timeline.prop.{position}.propertyPickWhip"));
    let outline = rect(&h, "timeline.header");
    let values = [0, 1, 2].map(|dimension| rect(&h, &format!("timeline.prop.{position}.value.{dimension}")));
    assert!(values.iter().all(|field| field.min.x >= whip.max.x && field.max.x <= outline.max.x), "{values:?} must clear {whip:?}, inside {outline:?}");
    let z = values[2].center();
    drag(&mut h, z, z + vec2(20.0, 0.0));
    let updated = h.state().session.active_comp().unwrap().layers[0]
        .props
        .prop("transform/position")
        .unwrap()
        .value_at(effectcraft_engine::time::Tick::ZERO)
        .components();
    assert!(updated[2] > -10000.0, "the moved Z field still receives its scrub");

    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "timeline.reveal.opacity", json!({})).unwrap();
    h.run_steps(4);
    let short = rect(&h, &format!("timeline.prop.{opacity}.value"));
    let whip = rect(&h, &format!("timeline.prop.{opacity}.propertyPickWhip"));
    assert!(short.max.x <= whip.min.x, "the short editor still fits at its original start");

    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "timeline.columnWidth", json!({"column": "in", "width": 122.0})).unwrap();
    h.state_mut()
        .session
        .execute("prop.set", json!({"layer": lid, "path": "transform/position", "value": [-100000000.0, -100000000.0, -100000000.0]}))
        .unwrap();
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "timeline.reveal.position", json!({})).unwrap();
    h.run_steps(4);

    let z_id = format!("timeline.prop.{position}.value.2");
    let outline = rect(&h, "timeline.header");
    assert!(rect(&h, &z_id).max.x > outline.max.x, "the wider editor needs horizontal scrolling");
    let bar = rect(&h, "timeline.outlineScroll");
    drag(&mut h, pos2(bar.min.x + 8.0, bar.center().y), pos2(bar.max.x + 40.0, bar.center().y));
    let scrolled = rect(&h, &z_id);
    assert!(scrolled.max.x <= outline.max.x, "the scroll range reaches the entire relocated field");
    click(&mut h, scrolled.center());
    let typing = rect(&h, &z_id);
    assert!(typing.width() > scrolled.width(), "the wider typing field is open");
    h.state_mut().ui.timeline.outline_scroll = f32::MAX;
    h.run_steps(3);
    assert!(rect(&h, &z_id).max.x <= outline.max.x, "the typing field remains wholly reachable");

    h.event(Event::Text("-100000001.0".to_owned()));
    h.step();
    press_key(&mut h, egui::Key::Tab);
    let position = h.state().session.active_comp().unwrap().layers[0]
        .props
        .prop("transform/position")
        .unwrap()
        .value_at(effectcraft_engine::time::Tick::ZERO)
        .components();
    assert_eq!(position[2], -100000001.0, "the relocated field accepts a typed edit");
}

/// A 3D Position with the default columns keeps its three fields left of the pick whip: only one
/// component is typed into at a time, so the values do not move for room the typing field never takes.
#[test]
fn timeline_3d_position_with_default_columns_stays_before_the_pick_whip() {
    let mut h = harness(1400.0);
    let ctx = h.ctx.clone();
    let layer = &h.state().session.active_comp().unwrap().layers[0];
    let (lid, position) = (layer.id.0, layer.props.prop("transform/position").unwrap().uid);
    h.state_mut().session.execute("layer.select", json!({"layers": [lid]})).unwrap();
    h.state_mut().session.execute("layer.setSwitch", json!({"layer": lid, "switch": "threeD", "value": true})).unwrap();
    h.state_mut().session.execute("prop.set", json!({"layer": lid, "path": "transform/position", "value": [960.0, 540.0, 0.0]})).unwrap();
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "timeline.reveal.position", json!({})).unwrap();
    h.run_steps(4);

    let whip = rect(&h, &format!("timeline.prop.{position}.propertyPickWhip"));
    let outline = rect(&h, "timeline.header");
    let values = [0, 1, 2].map(|dimension| rect(&h, &format!("timeline.prop.{position}.value.{dimension}")));
    assert!(values.iter().all(|field| field.max.x <= whip.min.x && field.max.x <= outline.max.x), "{values:?} must lie left of {whip:?}, inside {outline:?}");
}

/// #5904: the nested Wave dropdown must fit between its name and the property pick whip.
#[test]
fn timeline_wave_units_stay_visible_and_select_cycles() {
    use effectcraft_engine::project::LayerId;

    let mut h = harness(1400.0);
    let app = h.state_mut();
    let shape = app.session.execute("layer.newShape", json!({"kind": "rect", "stroke": "#ffffff", "strokeWidth": 5})).unwrap();
    let layer = LayerId(shape["layer"].as_u64().unwrap());
    let path = "contents/group/contents/stroke/wave/units";
    let units = app.session.active_comp().unwrap().layer(layer).unwrap().props.prop(path).unwrap();
    assert_eq!(units.value.as_enum(), 0, "Wave starts in Pixels");
    let uid = units.uid;
    app.ui.timeline.search = "Units".into();
    h.run_steps(4);

    let name = rect(&h, &format!("timeline.prop.{uid}.name"));
    let value = rect(&h, &format!("timeline.prop.{uid}.value"));
    let whip = rect(&h, &format!("timeline.prop.{uid}.propertyPickWhip"));
    let outline = rect(&h, "timeline.header");
    assert!(outline.min.x <= name.min.x && name.width() > 0.0 && name.max.x <= value.min.x, "{outline:?} {name:?} {value:?}");
    assert!(value.max.x <= whip.min.x && whip.max.x <= outline.max.x, "{value:?} {whip:?} {outline:?}");

    click(&mut h, value.center());
    let cycles = h.get_by_label("Cycles").rect().center();
    click(&mut h, cycles);
    let units = h.state().session.active_comp().unwrap().layer(layer).unwrap().props.prop(path).unwrap();
    assert_eq!(units.value.as_enum(), 1, "the menu selects Cycles");
}

/// #5940: like Wave Units, the Taper Length Units dropdown must fit between its name and the
/// property pick whip, and stay selectable.
#[test]
fn timeline_taper_units_stay_visible_and_select_percent() {
    use effectcraft_engine::project::LayerId;

    let mut h = harness(1400.0);
    let app = h.state_mut();
    let shape = app.session.execute("layer.newShape", json!({"kind": "rect", "stroke": "#ffffff", "strokeWidth": 5})).unwrap();
    let layer = LayerId(shape["layer"].as_u64().unwrap());
    let path = "contents/group/contents/stroke/taper/units";
    let units = app.session.active_comp().unwrap().layer(layer).unwrap().props.prop(path).unwrap();
    assert_eq!(units.value.as_enum(), 0, "Taper starts in Pixels");
    let uid = units.uid;
    app.ui.timeline.search = "Length Units".into();
    h.run_steps(4);

    let name = rect(&h, &format!("timeline.prop.{uid}.name"));
    let value = rect(&h, &format!("timeline.prop.{uid}.value"));
    let whip = rect(&h, &format!("timeline.prop.{uid}.propertyPickWhip"));
    let outline = rect(&h, "timeline.header");
    assert!(outline.min.x <= name.min.x && name.width() > 0.0 && name.max.x <= value.min.x, "{outline:?} {name:?} {value:?}");
    assert!(value.max.x <= whip.min.x && whip.max.x <= outline.max.x, "{value:?} {whip:?} {outline:?}");

    click(&mut h, value.center());
    let percent = h.get_by_label("Percent").rect().center();
    click(&mut h, percent);
    let units = h.state().session.active_comp().unwrap().layer(layer).unwrap().props.prop(path).unwrap();
    assert_eq!(units.value.as_enum(), 1, "the menu selects Percent");
}

/// An animated Wave dropdown cannot move left through the key navigator. Widening the
/// column before the keys should not shorten the name while the dropdown stays after the whip.
#[test]
fn timeline_wave_units_keep_their_name_space_when_keys_block_the_dropdown() {
    use effectcraft_engine::project::LayerId;
    use effectcraft_ui_egui::menus::invoke;

    let mut h = harness(1400.0);
    let ctx = h.ctx.clone();
    let app = h.state_mut();
    let shape = app.session.execute("layer.newShape", json!({"kind": "rect", "stroke": "#ffffff", "strokeWidth": 5})).unwrap();
    let layer = LayerId(shape["layer"].as_u64().unwrap());
    let path = "contents/group/contents/stroke/wave/units";
    let uid = app.session.active_comp().unwrap().layer(layer).unwrap().props.prop(path).unwrap().uid;
    app.session.execute("prop.addKey", json!({"layer": layer.0, "prop": uid, "time": 0.0, "value": 0})).unwrap();
    app.ui.timeline.search = "Units".into();
    for (column, visible) in [("in", true), ("keys", true), ("switches", false), ("comment", false), ("modes", false), ("parent", true)] {
        invoke(app, &ctx, "timeline.column", json!({"column": column, "visible": visible})).unwrap();
    }
    for column in ["in", "keys"] {
        invoke(app, &ctx, "timeline.moveColumn", json!({"column": column, "before": "parent"})).unwrap();
    }
    invoke(app, &ctx, "timeline.columnWidth", json!({"column": "name", "width": 120.0})).unwrap();
    let [narrow, wide] = [90.0, 122.0].map(|width| {
        invoke(h.state_mut(), &ctx, "timeline.columnWidth", json!({"column": "in", "width": width})).unwrap();
        h.run_steps(4);
        let name = rect(&h, &format!("timeline.prop.{uid}.name"));
        let keys = rect(&h, &format!("timeline.prop.{uid}.addKey"));
        let whip = rect(&h, &format!("timeline.prop.{uid}.propertyPickWhip"));
        let value = rect(&h, &format!("timeline.prop.{uid}.value"));
        assert!(name.max.x <= keys.min.x && keys.max.x <= whip.min.x && whip.max.x <= value.min.x, "{name:?} {keys:?} {whip:?} {value:?}");
        name.width()
    });
    assert!(wide >= narrow, "widening In reduced the label from {narrow} to {wide}");
}

/// #2747, #3685: with the name column moved last, the Switches column hidden or moved last, the
/// outline keeps room after it for the property values, which then sit inside the outline instead of
/// under the time graph, clear of the Parent & Link column's property pick whip.
#[test]
fn timeline_values_stay_in_the_outline_with_the_name_column_last() {
    let mut h = harness(1400.0);
    let ctx = h.ctx.clone();
    let layer = &h.state().session.active_comp().unwrap().layers[0];
    let (lid, uid) = (layer.id.0, layer.props.prop("transform/opacity").unwrap().uid);
    h.state_mut().session.execute("layer.select", json!({"layers": [lid]})).unwrap();
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "timeline.reveal.opacity", json!({})).unwrap();
    // The default order with Switches hidden: the values start after the Parent & Link column.
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "timeline.column", json!({"column": "switches", "visible": false})).unwrap();
    h.run_steps(4);
    let value = rect(&h, &format!("timeline.prop.{uid}.value"));
    let whip = rect(&h, &format!("timeline.prop.{uid}.propertyPickWhip"));
    assert!(value.min.x >= whip.max.x, "the value {value:?} is clear of the pick whip {whip:?}");
    assert!(value.max.x <= rect(&h, "timeline.header").max.x);
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "timeline.column", json!({"column": "switches", "visible": true})).unwrap();
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "timeline.moveColumn", json!({"column": "name"})).unwrap();
    h.run_steps(4);
    let value = rect(&h, &format!("timeline.prop.{uid}.value"));
    let outline = rect(&h, "timeline.header");
    assert!(value.min.x >= rect(&h, "timeline.header.name").max.x, "{value:?}");
    assert!(value.max.x <= outline.max.x, "the value {value:?} is inside the outline {outline:?}");
    // Switches moved after the name, last: the values start over it and the outline still holds
    // a 3D Position's three wide numbers.
    h.state_mut().session.execute("layer.setSwitch", json!({"layer": lid, "switch": "threeD", "value": true})).unwrap();
    h.state_mut().session.execute("prop.set", json!({"layer": lid, "path": "transform/position", "value": [-10000.0, -10000.0, -10000.0]})).unwrap();
    let position = h.state().session.active_comp().unwrap().layers[0].props.prop("transform/position").unwrap().uid;
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "timeline.reveal.position", json!({})).unwrap();
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "timeline.moveColumn", json!({"column": "switches"})).unwrap();
    h.run_steps(4);
    let z = rect(&h, &format!("timeline.prop.{position}.value.2"));
    let outline = rect(&h, "timeline.header");
    assert!(z.min.x >= rect(&h, "timeline.header.switches").min.x, "{z:?}");
    assert!(z.max.x <= outline.max.x, "the value {z:?} is inside the outline {outline:?}");
}

/// #2747: in the Project panel an optional column's header edge drags to resize it, moving the
/// next column, and a double-click gives it its default width again; dragging a header moves
/// its column.
#[test]
fn project_columns_resize_and_move_by_dragging_headers() {
    let mut h = harness(1400.0);
    h.state_mut().ui.start_screen = false;
    // The narrowest Name column leaves room for the optional columns.
    h.state_mut().ui.project_name_w = Some(1.0);
    h.run_steps(3);
    assert_eq!(h.state().ui.project_columns.first().map(String::as_str), Some("type"));
    // The Type column's default width: setting it back to its default says which that is.
    let default_w = effectcraft_ui_egui::panels::project::set_column_width(&mut h.state_mut().ui, "type", None).unwrap();
    h.run_steps(2);
    let size0 = rect(&h, "project.sort.size").min.x;
    let edge = rect(&h, "project.column.type.edge").center();
    drag(&mut h, edge, edge + vec2(40.0, 0.0));
    assert!(rect(&h, "project.sort.size").min.x > size0 + 20.0, "the Size column moved right");
    let edge = rect(&h, "project.column.type.edge").center();
    h.input_mut().events.push(Event::PointerMoved(edge));
    for _ in 0..2 {
        h.input_mut().events.push(Event::PointerButton { pos: edge, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() });
        h.step();
        h.input_mut().events.push(Event::PointerButton { pos: edge, button: egui::PointerButton::Primary, pressed: false, modifiers: Default::default() });
    }
    h.run_steps(3);
    assert!(h.state().ui.project_col_widths.is_empty());
    assert!((rect(&h, "project.sort.size").min.x - size0).abs() < 1.0);
    // A drag that takes the edge out of the header and back: the column keeps following it.
    let edge = rect(&h, "project.column.type.edge").center();
    let out = pos2(rect(&h, "project.columns").max.x + 150.0, edge.y);
    drag_path(&mut h, &[edge, out, edge + vec2(20.0, 0.0)]);
    let w = h.state().ui.project_col_widths["type"];
    assert!(w < default_w + 30.0, "the drag back narrowed the column again: {w}");
    // Focused, an edge resizes its column with Left / Right Arrow, the Name column's too.
    h.get_by_label("Resize the Type column").focus();
    h.run_steps(2);
    press_key(&mut h, egui::Key::ArrowLeft);
    let narrowed = h.state().ui.project_col_widths["type"];
    assert!(narrowed < w, "Left Arrow narrows the column: {w} → {narrowed}");
    // Widened by keys until its edge would leave the header, the header scrolls to keep the focused
    // edge in view, and the keys still narrow it again.
    for key in [egui::Key::ArrowRight, egui::Key::ArrowLeft] {
        for _ in 0..60 {
            for pressed in [true, false] {
                h.input_mut().events.push(Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: Default::default() });
            }
        }
        h.run_steps(3);
        if key == egui::Key::ArrowRight {
            let edge = rect(&h, "project.column.type.edge");
            assert!(edge.intersect(rect(&h, "project.columns")).is_positive(), "the focused edge was scrolled into view: {edge:?}");
            assert!(h.state().ui.project_hscroll > 0.0);
        }
    }
    assert_eq!(h.state().ui.project_col_widths["type"], narrowed);
    // Enter on the focused edge gives the column its default width again.
    press_key(&mut h, egui::Key::Enter);
    assert!(h.state().ui.project_col_widths.is_empty());
    h.state_mut().ui.project_name_w = Some(140.0);
    h.get_by_label("Resize the Name column").focus();
    h.run_steps(2);
    press_key(&mut h, egui::Key::ArrowLeft);
    assert!(h.state().ui.project_name_w.is_some_and(|w| w < 140.0), "Left Arrow narrows the Name column");

    // Drag the Size header onto the left half of the Type header.
    h.state_mut().ui.project_hscroll = 0.0;
    h.run_steps(2);
    let size = rect(&h, "project.sort.size");
    let ty = rect(&h, "project.sort.type");
    drag(&mut h, pos2(size.min.x + 8.0, size.center().y), pos2(ty.min.x + 5.0, ty.center().y));
    assert_eq!(h.state().ui.project_columns.first().map(String::as_str), Some("size"));
    h.run_steps(2);
    assert!(rect(&h, "project.sort.size").max.x <= rect(&h, "project.sort.type").min.x + 1.0);
    // The same through the command (keyboard and automation); a hidden column can't move.
    let ctx = h.ctx.clone();
    let r = effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "project.moveColumn", json!({"column": "fps", "before": "size"})).unwrap();
    assert_eq!(r["order"][0], "fps");
    assert!(effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "project.moveColumn", json!({"column": "path"})).is_err());
}

/// The Project panel's Name column edge drags to resize the column, and a double-click on the
/// edge fits the names again.
#[test]
fn project_name_column_edge_resizes_and_fits_again() {
    let mut h = harness(1400.0);
    h.state_mut().ui.start_screen = false;
    h.run_steps(3);
    let before = rect(&h, "project.nameColumn.edge").center();
    drag(&mut h, before, before + vec2(80.0, 0.0));
    assert!(h.state().ui.project_name_w.is_some());
    let edge = rect(&h, "project.nameColumn.edge").center();
    assert!((edge.x - (before.x + 80.0)).abs() < 2.0, "{edge:?} after dragging from {before:?}");
    h.input_mut().events.push(Event::PointerMoved(edge));
    // A double-click, one press per step as the runtime takes them.
    for _ in 0..2 {
        h.input_mut().events.push(Event::PointerButton { pos: edge, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() });
        h.step();
        h.input_mut().events.push(Event::PointerButton { pos: edge, button: egui::PointerButton::Primary, pressed: false, modifiers: Default::default() });
    }
    h.run_steps(3);
    assert_eq!(h.state().ui.project_name_w, None);
    assert!((rect(&h, "project.nameColumn.edge").center().x - before.x).abs() < 1.0);
}

/// The header of the column labelled `label`, as assistive technology sees it.
fn column_headers(h: &Harness<'_, EffectcraftApp>, label: &str) -> usize {
    h.query_all_by_label(label).filter(|n| n.accesskit_node().role() == egui::accesskit::Role::ColumnHeader).count()
}

/// A Timeline header scrolled out of the outline is still reached by Tab, which scrolls it into
/// view; so is the edge that resizes its column.
#[test]
fn tab_reveals_an_offscreen_timeline_header_and_its_edge() {
    let mut h = harness(1100.0);
    h.state_mut().session.prefs.general.language = "en".into();
    let ctx = h.ctx.clone();
    for c in ["keys", "comment", "modes", "parent", "in", "out", "duration", "stretch"] {
        effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "timeline.column", json!({"column": c, "visible": true})).unwrap();
    }
    h.run_steps(3);
    let outline = rect(&h, "timeline.header");
    assert!(rect(&h, "timeline.header.stretch").min.x >= outline.max.x, "Stretch starts outside the outline");
    assert_eq!(h.state().ui.timeline.outline_scroll, 0.0);
    assert_eq!(column_headers(&h, "Stretch"), 1, "an offscreen header is in the tree");
    // Tab from the header before it.
    let duration = h.query_all_by_label("Duration").find(|n| n.accesskit_node().role() == egui::accesskit::Role::ColumnHeader).unwrap();
    duration.focus();
    h.run_steps(2);
    press_key(&mut h, egui::Key::Tab);
    let stretch = h.query_all_by_label("Stretch").find(|n| n.accesskit_node().role() == egui::accesskit::Role::ColumnHeader).unwrap();
    assert!(stretch.is_focused(), "Tab reaches the offscreen header");
    assert!(h.state().ui.timeline.outline_scroll > 0.0);
    assert!(rect(&h, "timeline.header.stretch").intersect(outline).is_positive(), "it is scrolled into view");

    // Back at the start, an edge outside the outline takes the focus too, and shows itself.
    h.state_mut().ui.timeline.outline_scroll = 0.0;
    h.run_steps(2);
    assert!(h.state().auto.find("timeline.header.stretch.edge").is_none());
    h.get_by_label("Resize the Stretch column").focus();
    h.run_steps(3);
    assert!(h.state().ui.timeline.outline_scroll > 0.0);
    assert!(rect(&h, "timeline.header.stretch.edge").intersect(outline).is_positive(), "the focused edge is in view");
}

/// The first press of an arrow key after the focus came to an edge resizes it and leaves the focus
/// where it is.
#[test]
fn an_arrow_key_right_after_the_focus_arrives_does_not_move_it() {
    let mut h = harness(1400.0);
    h.state_mut().session.prefs.general.language = "en".into();
    let node = h.get_by_label("Resize the Layer Name column");
    node.focus();
    h.step();
    let before = rect(&h, "timeline.header.name").width();
    h.input_mut().events.push(Event::Key { key: egui::Key::ArrowRight, physical_key: None, pressed: true, repeat: false, modifiers: Default::default() });
    h.step();
    h.input_mut().events.push(Event::Key { key: egui::Key::ArrowRight, physical_key: None, pressed: false, repeat: false, modifiers: Default::default() });
    h.run_steps(3);
    assert!(h.get_by_label("Resize the Layer Name column").is_focused(), "the focus stayed on the edge");
    assert!(rect(&h, "timeline.header.name").width() > before, "and the arrow widened the column");
}

/// A column moved one step and back is where it was, also past hidden columns.
#[test]
fn a_column_moved_by_keys_one_step_and_back_is_where_it_was() {
    let mut h = harness(1400.0);
    h.state_mut().session.prefs.general.language = "en".into();
    h.get_by_label("Layer Name").focus();
    h.run_steps(2);
    press_key(&mut h, egui::Key::ArrowRight);
    assert!(!h.state().ui.timeline.column_order.is_empty(), "the column moved");
    press_key(&mut h, egui::Key::ArrowLeft);
    assert!(h.state().ui.timeline.column_order.is_empty(), "one step back restores the default order: {:?}", h.state().ui.timeline.column_order);
}

/// The Label and # headers are one node each for assistive technology.
#[test]
fn label_and_number_headers_are_one_node_each() {
    let mut h = harness(1400.0);
    h.state_mut().session.prefs.general.language = "en".into();
    let ctx = h.ctx.clone();
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "timeline.column", json!({"column": "num", "visible": true})).unwrap();
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "timeline.column", json!({"column": "label", "visible": true})).unwrap();
    h.run_steps(3);
    assert_eq!(column_headers(&h, "Label"), 1);
    assert_eq!(column_headers(&h, "#"), 1);
}

/// A header dragged out of the header row and released there does not move its column.
#[test]
fn a_header_released_outside_the_header_row_moves_nothing() {
    let mut h = harness(1400.0);
    h.state_mut().ui.start_screen = false;
    let ctx = h.ctx.clone();
    for c in ["in", "out"] {
        effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "timeline.column", json!({"column": c, "visible": true})).unwrap();
    }
    h.run_steps(3);
    let header = rect(&h, "timeline.header");
    let from = rect(&h, "timeline.header.in").center();
    // Into the time graph, right of the outline.
    drag(&mut h, from, pos2(header.max.x + 100.0, from.y));
    assert!(h.state().ui.timeline.column_order.is_empty(), "released over the time graph: {:?}", h.state().ui.timeline.column_order);
    // Still in the header row's columns, the same drag moves it.
    drag(&mut h, from, pos2(header.max.x - 2.0, from.y));
    assert!(!h.state().ui.timeline.column_order.is_empty(), "released over the header: moved");
    h.state_mut().ui.timeline.column_order.clear();
    // The Project panel's headers: released below the header row.
    h.run_steps(2);
    let size = rect(&h, "project.sort.size");
    let ty = rect(&h, "project.sort.type");
    drag(&mut h, pos2(size.min.x + 8.0, size.center().y), pos2(ty.min.x + 5.0, ty.center().y + 150.0));
    assert_eq!(h.state().ui.project_columns.first().map(String::as_str), Some("type"), "released below the header: nothing moved");
    drag(&mut h, pos2(size.min.x + 8.0, size.center().y), pos2(ty.min.x + 5.0, ty.center().y));
    assert_eq!(h.state().ui.project_columns.first().map(String::as_str), Some("size"), "released on the header: moved");
}

/// Tab goes through the Timeline's resize edges left to right, whatever order the columns have.
#[test]
fn tab_goes_through_the_timeline_edges_in_the_columns_order() {
    let mut h = harness(1400.0);
    h.state_mut().session.prefs.general.language = "en".into();
    let ctx = h.ctx.clone();
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "timeline.column", json!({"column": "in", "visible": true})).unwrap();
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "timeline.moveColumn", json!({"column": "in", "before": "name"})).unwrap();
    h.run_steps(3);
    assert!(rect(&h, "timeline.header.in").min.x < rect(&h, "timeline.header.name").min.x);
    h.get_by_label("Resize the In column").focus();
    h.run_steps(2);
    press_key(&mut h, egui::Key::Tab);
    assert!(h.get_by_label("Resize the Layer Name column").is_focused(), "the next edge is the one right of it");
}

/// A right-click on the Project Name column's edge opens the Columns menu.
#[test]
fn a_right_click_on_the_project_name_edge_opens_the_columns_menu() {
    let mut h = harness(1400.0);
    h.state_mut().ui.start_screen = false;
    h.state_mut().session.prefs.general.language = "en".into();
    h.run_steps(3);
    let at = rect(&h, "project.nameColumn.edge").center();
    h.event(Event::PointerMoved(at));
    h.step();
    for pressed in [true, false] {
        h.event(Event::PointerButton { pos: at, button: egui::PointerButton::Secondary, pressed, modifiers: Default::default() });
        h.step();
    }
    h.run_steps(3);
    assert!(h.query_by_label("Columns").is_some(), "the Columns menu opened");
}

/// Dropped over the frozen Name column, a Project header goes before the first column in view, not
/// before one hidden under Name.
#[test]
fn a_project_header_dropped_over_the_frozen_columns_targets_a_column_in_view() {
    let mut h = harness(1100.0);
    let app = h.state_mut();
    app.ui.project_name_w = Some(120.0);
    app.ui.project_columns = vec!["type".into(), "size".into(), "comment".into()];
    // Type, then Size, are the narrowest they get; Comment is wide, so the panel scrolls.
    for (key, w) in [("type", 0.0), ("size", 0.0), ("comment", 1400.0)] {
        effectcraft_ui_egui::panels::project::set_column_width(&mut app.ui, key, Some(w)).unwrap();
    }
    // Scrolled just far enough to take Type, but not Size, under Name.
    app.ui.project_hscroll = 36.0;
    h.run_steps(3);
    assert!(h.state().auto.find("project.sort.type").is_none(), "Type is scrolled under Name");
    assert!(h.state().auto.find("project.sort.size").is_some());
    let name = rect(&h, "project.sort.name");
    let comment = rect(&h, "project.sort.comment");
    drag(&mut h, pos2(comment.min.x + 8.0, comment.center().y), name.center());
    let cols = h.state().ui.project_columns.clone();
    let at = |k: &str| cols.iter().position(|c| c == k).unwrap();
    assert!(at("type") < at("comment") && at("comment") < at("size"), "{cols:?}");
}

/// A width asked for is bounded, so the columns' sum stays a number.
#[test]
fn column_widths_are_bounded() {
    let mut h = harness(1400.0);
    h.state_mut().ui.start_screen = false;
    let ctx = h.ctx.clone();
    for column in ["name", "comment"] {
        let r = effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "timeline.columnWidth", json!({"column": column, "width": 3.0e38})).unwrap();
        assert!(r["width"].as_f64().is_some_and(|w| w < 1.0e6), "{r}");
    }
    let w = effectcraft_ui_egui::panels::project::set_column_width(&mut h.state_mut().ui, "type", Some(3.0e38)).unwrap();
    assert!(w.is_finite() && w < 1.0e6, "{w}");
    h.run_steps(3);
    assert!(rect(&h, "timeline.header.name").width().is_finite());
    assert!(h.state().ui.timeline.outline_scroll.is_finite());
}

/// A group row's effect switch is not drawn at the slot of a hidden Switches column, which can
/// lie over the effect's name.
#[test]
fn a_group_row_has_no_effect_switch_when_the_switches_column_is_hidden() {
    let mut h = harness(1400.0);
    let ctx = h.ctx.clone();
    let layer = h.state().session.active_comp().unwrap().layers[0].id.0;
    let fx = h.state_mut().session.execute("effect.apply", json!({"layers": [layer], "effect": "ec.blur.gaussian"})).unwrap()["effects"][0].as_u64().unwrap();
    let effects = h.state().session.active_comp().unwrap().layer(effectcraft_engine::project::LayerId(layer)).unwrap().props.sub("effects").unwrap().uid;
    h.state_mut().ui.timeline.open_layers.insert(layer);
    h.state_mut().ui.timeline.open_groups.insert(effects);
    h.run_steps(3);
    let id = format!("timeline.group.{fx}.fx");
    assert!(h.state().auto.find(&id).is_some(), "the switch shows with Switches");
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "timeline.moveColumn", json!({"column": "switches", "before": "name"})).unwrap();
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "timeline.column", json!({"column": "switches", "visible": false})).unwrap();
    h.run_steps(3);
    assert!(h.state().auto.find(&id).is_none(), "no switch over the name");
}

/// Without a twirled-open property row the outline keeps no room for values: columns that fit
/// need no scroll bar; opening a property row brings the room back.
#[test]
fn timeline_outline_keeps_room_for_values_only_with_value_rows() {
    let mut h = harness(640.0);
    let ctx = h.ctx.clone();
    for c in ["av", "keys", "label", "num", "comment", "switches", "modes", "parent", "in", "out", "duration", "stretch"] {
        effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "timeline.column", json!({"column": c, "visible": false})).unwrap();
    }
    h.run_steps(4);
    assert!(h.state().auto.find("timeline.outlineScroll").is_none(), "only the name column: it fits");
    let lid = h.state().session.active_comp().unwrap().layers[0].id.0;
    h.state_mut().session.execute("layer.select", json!({"layers": [lid]})).unwrap();
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "timeline.reveal.opacity", json!({})).unwrap();
    h.run_steps(4);
    assert!(h.state().auto.find("timeline.outlineScroll").is_some(), "a property row needs room for its value");
}

/// A property editor moved past the pick whip stays where it is when it is clicked to type, and the
/// outline scrolls to show it; the outline's scroll range does not depend on the rows in view.
#[test]
fn timeline_moved_editor_stays_put_when_clicked_and_its_room_outlasts_its_row_in_view() {
    let mut h = harness(1400.0);
    let ctx = h.ctx.clone();
    for _ in 0..40 {
        h.state_mut().session.execute("layer.newSolid", json!({"name": "Filler", "color": "#406080", "width": 640, "height": 360})).unwrap();
    }
    let layer = h.state().session.active_comp().unwrap().layers.last().unwrap();
    let (lid, position) = (layer.id.0, layer.props.prop("transform/position").unwrap().uid);
    h.state_mut().session.execute("layer.select", json!({"layers": [lid]})).unwrap();
    h.state_mut().session.execute("layer.setSwitch", json!({"layer": lid, "switch": "threeD", "value": true})).unwrap();
    h.state_mut()
        .session
        .execute("prop.set", json!({"layer": lid, "path": "transform/position", "value": [-100000000.0, -100000000.0, -100000000.0]}))
        .unwrap();
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "timeline.reveal.position", json!({})).unwrap();
    h.state_mut().ui.timeline.scroll_y = f32::MAX;
    h.run_steps(4);
    let field = |h: &Harness<'_, EffectcraftApp>| rect(h, &format!("timeline.prop.{position}.value.0"));
    let outline = rect(&h, "timeline.header");
    // The default columns: a value this wide goes past the pick whip, mostly out of the outline.
    let rest = field(&h);
    assert!(rest.min.x > rect(&h, "timeline.header.parent").min.x, "the editor moved past the Parent & Link column: {rest:?}");
    // Clicked to type, it neither jumps nor stays out of view.
    click(&mut h, pos2((rest.min.x + outline.max.x.min(rest.max.x)) / 2.0, rest.center().y));
    h.run_steps(3);
    let typing = rect(&h, &format!("timeline.prop.{position}.value.2"));
    assert!((field(&h).min.x - rest.min.x).abs() < 3.0 + h.state().ui.timeline.outline_scroll, "{rest:?} → {:?}", field(&h));
    assert!(typing.max.x <= outline.max.x + 1.0, "the typing editor is scrolled into view: {typing:?} in {outline:?}");
    assert!(h.state().ui.timeline.outline_scroll > 0.0);
    // Its row scrolled out of view, the room for it stays: the position holds.
    h.event(Event::Key { key: egui::Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: Default::default() });
    h.run_steps(2);
    let scrolled = h.state().ui.timeline.outline_scroll;
    h.state_mut().ui.timeline.scroll_y = 0.0;
    h.run_steps(4);
    assert!(h.state().auto.find(&format!("timeline.prop.{position}.value.0")).is_none(), "the row is out of view");
    assert_eq!(h.state().ui.timeline.outline_scroll, scrolled, "the horizontal scroll stays");
    assert!(h.state().auto.find("timeline.outlineScroll").is_some(), "and so does the scroll bar");
}

/// #4894: the Layer Styles dialog's Slider controls (Drop Shadow's Distance) give each typed value
/// its own undo step, as the other number fields do. The value box is at the right of the slider.
#[test]
fn typed_layer_style_slider_values_are_one_undo_step_each() {
    let mut h = harness(1400.0);
    let lid = open_drop_shadow(&mut h, 100);
    let field = "dialog.layerStyle.value.dropShadow/distance";
    let before = h.state().session.history.undo.len();
    for v in ["30", "40"] {
        let r = rect(&h, field);
        click(&mut h, pos2(r.max.x - 6.0, r.center().y));
        h.run_steps(2);
        assert!(h.ctx.egui_wants_keyboard_input(), "{field} takes the keyboard");
        let select_all = |pressed| Event::Key { key: egui::Key::A, physical_key: None, pressed, repeat: false, modifiers: egui::Modifiers::COMMAND };
        h.input_mut().events.extend([select_all(true), select_all(false), Event::Text(v.into())]);
        h.step();
        // Tab leaves the field (Enter may also press the dialog's OK).
        let tab = |pressed| Event::Key { key: egui::Key::Tab, physical_key: None, pressed, repeat: false, modifiers: Default::default() };
        h.input_mut().events.extend([tab(true), tab(false)]);
        h.run_steps(3);
        assert_eq!(style_value(&mut h, lid, "distance"), v.parse::<f64>().unwrap(), "{field}: {v} is applied");
    }
    assert_eq!(h.state().session.history.undo.len(), before + 2, "one undo step for each typed value");
}
