//! #1306 (from #1072): a property driven by an expression shows its value in red, the expression
//! colour, in the Timeline, Effect Controls and the Properties panel, as in After Effects: scalars,
//! every part of a vector (with its separator) and both parts of an angle (with its sign), hovered
//! and dragged too, in dark and light themes. A disabled, removed or empty expression shows the
//! ordinary colour again. The tests read the colour the value text is painted with (the frame's
//! text shapes: the numbers are painted with an override colour, the separator and sign as plain
//! text), and require every expected part to be there.

use effectcraft_engine::Session;
use effectcraft_engine::project::{LayerId, PropGroup};
use effectcraft_ui_egui::EffectcraftApp;
use effectcraft_ui_egui::dock::PanelKind;
use effectcraft_ui_egui::theme::ThemeKind;
use egui::accesskit::Role;
use egui::epaint::Shape;
use egui::{Color32, Event, Key, Modifiers, PointerButton, Pos2, Rect, pos2, vec2};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use serde_json::json;

const TIMELINE: &str = "timeline.prop";
const EFFECT_CONTROLS: &str = "effectControls.prop";
const PROPERTIES: &str = "properties.prop";

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    /// Two components (X, Y).
    Vector,
    /// Revolutions, sign and degrees.
    Angle,
    Scalar,
}

/// A property whose value the tests check, and the panels that must show it.
#[derive(Clone, Copy, Debug)]
struct Checked {
    uid: u64,
    kind: Kind,
    panels: &'static [&'static str],
}

/// A comp with one solid and the Transform effect on it.
struct Ids {
    layer: u64,
    /// Transform Position, Rotation and Opacity (Timeline and Properties panel), and the Transform
    /// effect's Position, Rotation and Opacity (Effect Controls).
    driven: [Checked; 6],
    /// Transform Scale: no expression.
    scale: Checked,
}

fn setup() -> (Harness<'static, EffectcraftApp>, Ids) {
    setup_in(Session::default())
}

fn setup_in(mut s: Session) -> (Harness<'static, EffectcraftApp>, Ids) {
    s.execute("comp.new", json!({"name": "E", "width": 320, "height": 180, "duration": 4})).unwrap();
    let l = s.execute("layer.newSolid", json!({"color": "#406080"})).unwrap()["layer"].as_u64().unwrap();
    let fx = s.execute("effect.apply", json!({"layers": [l], "effect": "Transform"})).unwrap()["effects"][0].as_u64().unwrap();
    let layer = s.active_comp().unwrap().layer(LayerId(l)).unwrap().clone();
    let uid = |path: &str| layer.props.prop(path).unwrap_or_else(|| panic!("no {path}")).uid;
    let g: &PropGroup = layer.props.find_group(fx).unwrap();
    let fuid = |m: &str| g.get(m).unwrap_or_else(|| panic!("no effect {m}")).uid;
    const LAYER: &[&str] = &[TIMELINE, PROPERTIES];
    const EFFECT: &[&str] = &[EFFECT_CONTROLS];
    let c = |uid, kind, panels| Checked { uid, kind, panels };
    let ids = Ids {
        layer: l,
        driven: [
            c(uid("transform/position"), Kind::Vector, LAYER),
            c(uid("transform/rotation"), Kind::Angle, LAYER),
            c(uid("transform/opacity"), Kind::Scalar, LAYER),
            c(fuid("position"), Kind::Vector, EFFECT),
            c(fuid("rotation"), Kind::Angle, EFFECT),
            c(fuid("opacity"), Kind::Scalar, EFFECT),
        ],
        scale: c(uid("transform/scale"), Kind::Vector, LAYER),
    };
    let transform = layer.props.sub("transform").unwrap().uid;
    s.state.selected_layers = vec![LayerId(l)];
    let mut app = EffectcraftApp::new(s);
    app.show_panel(PanelKind::EffectControls);
    app.ui.timeline.open_layers.insert(l);
    app.ui.timeline.open_groups.insert(transform);
    let mut h = Harness::builder().with_size(vec2(1600.0, 1000.0)).with_context_setup(effectcraft_ui_egui::framework::install_headless).build_eframe(|_| app);
    h.run_steps(4);
    (h, ids)
}

fn set_expression(h: &mut Harness<'_, EffectcraftApp>, ids: &Ids, prop: u64, p: &serde_json::Value) {
    let mut p = p.clone();
    p["layer"] = json!(ids.layer);
    p["prop"] = json!(prop);
    h.state_mut().session.execute("prop.setExpression", p).unwrap();
}

fn set_theme(h: &mut Harness<'_, EffectcraftApp>, theme: ThemeKind) {
    let ctx = h.ctx.clone();
    h.state_mut().set_theme(&ctx, theme);
    h.run_steps(3);
}

fn rect_of(h: &Harness<'_, EffectcraftApp>, id: &str) -> Rect {
    let e = h.state().auto.find(id).unwrap_or_else(|| panic!("no {id}: the part isn't shown"));
    Rect::from_min_size(pos2(e.rect[0], e.rect[1]), vec2(e.rect[2], e.rect[3]))
}

/// The area of `c`'s value in `panel`, every expected part required: both components of a vector,
/// the revolutions and degrees of an angle (the separator and sign lie between them).
fn value_area(h: &Harness<'_, EffectcraftApp>, panel: &str, c: Checked) -> Rect {
    let uid = c.uid;
    match c.kind {
        Kind::Vector => rect_of(h, &format!("{panel}.{uid}.value.0")).union(rect_of(h, &format!("{panel}.{uid}.value.1"))),
        Kind::Angle => rect_of(h, &format!("{panel}.{uid}.revolutions")).union(rect_of(h, &format!("{panel}.{uid}.value"))),
        Kind::Scalar => rect_of(h, &format!("{panel}.{uid}.value")),
    }
}

/// The text painted inside `area` in the last frame, with its colour.
fn texts(h: &Harness<'_, EffectcraftApp>, area: Rect) -> Vec<(String, Color32)> {
    fn walk(s: &Shape, area: Rect, out: &mut Vec<(String, Color32)>) {
        match s {
            Shape::Vec(v) => v.iter().for_each(|s| walk(s, area, out)),
            Shape::Text(t) if area.expand(1.0).contains_rect(t.visual_bounding_rect()) && !t.galley.text().trim().is_empty() => {
                out.push((t.galley.text().trim().to_string(), t.override_text_color.unwrap_or(t.fallback_color)));
            }
            _ => {}
        }
    }
    let mut out = vec![];
    for c in &h.output().shapes {
        walk(&c.shape, area, &mut out);
    }
    out
}

/// `c`'s value in `panel` shows every part, all in `want`: two numbers and (in the Timeline) the
/// `,` of a vector, the revolutions, sign and degrees of an angle, the number of a scalar.
fn assert_value(h: &Harness<'_, EffectcraftApp>, panel: &str, c: Checked, want: Color32, what: &str) {
    let shown = texts(h, value_area(h, panel, c));
    let numbers = shown.iter().filter(|(s, _)| s.chars().any(|ch| ch.is_ascii_digit())).count();
    let has = |text: &str| shown.iter().any(|(s, _)| s == text);
    let ctx = format!("{what}: {:?} @{} in {panel}: {shown:?}", c.kind, c.uid);
    match c.kind {
        Kind::Vector => {
            assert!(numbers >= 2, "{ctx}: both components");
            if panel == TIMELINE {
                assert!(has(","), "{ctx}: the separator");
            }
        }
        Kind::Angle => {
            assert!(numbers >= 2, "{ctx}: revolutions and degrees");
            assert!(has("+") || has("-"), "{ctx}: the sign");
        }
        Kind::Scalar => assert!(numbers >= 1, "{ctx}: the number"),
    }
    assert!(shown.iter().all(|(_, col)| *col == want), "{ctx}: want {want:?}");
}

/// Every checked property in every panel it belongs to.
fn assert_all(h: &Harness<'_, EffectcraftApp>, checked: &[Checked], want: Color32, what: &str) {
    for c in checked {
        for panel in c.panels {
            assert_value(h, panel, *c, want, what);
        }
    }
}

/// Expression-driven values are red in every panel, in both themes; Scale (none) stays blue.
#[test]
fn expression_driven_values_are_red_in_every_panel() {
    let (mut h, ids) = setup();
    for c in ids.driven {
        set_expression(&mut h, &ids, c.uid, &json!({"expression": "value"}));
    }
    for theme in [ThemeKind::Dark, ThemeKind::Light] {
        set_theme(&mut h, theme);
        let t = h.state().tokens;
        assert_ne!(t.expr_text, t.hot_text);
        assert_all(&h, &ids.driven, t.expr_text, &format!("{theme:?} expression"));
        assert_all(&h, &[ids.scale], t.hot_text, &format!("{theme:?} no expression"));
    }
}

/// Disabled, removed or whitespace-only: the ordinary colour; enabled again: red. Every part of
/// every value is checked again after each change, in both themes.
#[test]
fn expression_state_changes_switch_the_colour() {
    let (mut h, ids) = setup();
    let states = [
        (json!({"expression": "value"}), true, "enabled"),
        (json!({"enabled": false}), false, "disabled"),
        (json!({"enabled": true}), true, "enabled again"),
        (json!({"expression": ""}), false, "removed"),
        (json!({"expression": "value"}), true, "set again"),
        (json!({"expression": "   "}), false, "whitespace only"),
    ];
    for theme in [ThemeKind::Dark, ThemeKind::Light] {
        set_theme(&mut h, theme);
        let t = h.state().tokens;
        for (p, red, what) in &states {
            for c in ids.driven {
                set_expression(&mut h, &ids, c.uid, p);
            }
            h.run_steps(3);
            let want = if *red { t.expr_text } else { t.hot_text };
            assert_all(&h, &ids.driven, want, &format!("{theme:?} {what}"));
            assert_all(&h, &[ids.scale], t.hot_text, &format!("{theme:?} {what}: Scale"));
        }
    }
}

fn hover(h: &mut Harness<'_, EffectcraftApp>, at: Pos2) {
    h.input_mut().events.push(Event::PointerMoved(at));
    h.run_steps(2);
}

/// Hovering a value (an ordinary one takes the hover accent) keeps an expression-driven one red,
/// in every panel and both themes.
#[test]
fn a_hovered_expression_value_stays_red() {
    let (mut h, ids) = setup();
    let opacity = ids.driven.iter().filter(|c| c.kind == Kind::Scalar).copied().collect::<Vec<_>>();
    for c in &opacity {
        set_expression(&mut h, &ids, c.uid, &json!({"expression": "value"}));
    }
    h.run_steps(3);
    for theme in [ThemeKind::Dark, ThemeKind::Light] {
        set_theme(&mut h, theme);
        let t = h.state().tokens;
        for c in &opacity {
            for panel in c.panels {
                let area = value_area(&h, panel, *c);
                hover(&mut h, area.center());
                let at = h.ctx.input(|i| i.pointer.hover_pos());
                assert!(at.is_some_and(|p| area.contains(p)), "{theme:?} {panel}: the pointer is over the value");
                assert_value(&h, panel, *c, t.expr_text, &format!("{theme:?} hovered"));
            }
        }
        // An ordinary value does take the hover accent.
        let area = value_area(&h, TIMELINE, ids.scale);
        let x = rect_of(&h, &format!("{TIMELINE}.{}.value.0", ids.scale.uid)).center();
        hover(&mut h, x);
        let shown = texts(&h, area);
        assert!(shown.iter().any(|(_, c)| *c == t.accent_hover), "{theme:?} an ordinary hovered value: {shown:?}");
        hover(&mut h, pos2(5.0, 5.0));
    }
}

/// Dragging (scrubbing) an expression-driven value keeps it red while the drag is on, in the
/// Timeline and Effect Controls.
#[test]
fn a_dragged_expression_value_stays_red() {
    let (mut h, ids) = setup();
    let opacity = ids.driven.iter().filter(|c| c.kind == Kind::Scalar).copied().collect::<Vec<_>>();
    for c in &opacity {
        set_expression(&mut h, &ids, c.uid, &json!({"expression": "value"}));
    }
    h.run_steps(3);
    let t = h.state().tokens;
    for (c, panel) in [(opacity[0], TIMELINE), (opacity[1], EFFECT_CONTROLS)] {
        let at = value_area(&h, panel, c).center();
        h.input_mut().events.push(Event::PointerMoved(at));
        h.step();
        h.input_mut().events.push(Event::PointerButton { pos: at, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
        h.step();
        for k in 1..=4 {
            h.input_mut().events.push(Event::PointerMoved(at + vec2(3.0 * k as f32, 0.0)));
            h.step();
        }
        assert!(h.ctx.dragged_id().is_some(), "{panel}: a drag is on");
        assert_value(&h, panel, c, t.expr_text, &format!("{panel} dragged"));
        let end = at + vec2(12.0, 0.0);
        h.input_mut().events.push(Event::PointerButton { pos: end, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
        h.run_steps(3);
        hover(&mut h, pos2(5.0, 5.0));
    }
}

/// Separate Dimensions: X Position and Y Position are separate scalars, so an expression on X Position
/// turns only X red, in the Timeline and Properties panel and both themes; Y Position stays blue.
#[test]
fn separated_position_colours_each_dimension_on_its_own() {
    let (mut h, ids) = setup();
    h.state_mut().session.execute("prop.separateDimensions", json!({"layer": ids.layer, "value": true})).unwrap();
    let uid = |h: &Harness<'_, EffectcraftApp>, path: &str| {
        let s = &h.state().session;
        s.active_comp().unwrap().layer(LayerId(ids.layer)).unwrap().props.prop(path).unwrap_or_else(|| panic!("no {path}")).uid
    };
    const LAYER: &[&str] = &[TIMELINE, PROPERTIES];
    let x = Checked { uid: uid(&h, "transform/positionX"), kind: Kind::Scalar, panels: LAYER };
    let y = Checked { uid: uid(&h, "transform/positionY"), kind: Kind::Scalar, panels: LAYER };
    set_expression(&mut h, &ids, x.uid, &json!({"expression": "value"}));
    h.run_steps(3);
    for theme in [ThemeKind::Dark, ThemeKind::Light] {
        set_theme(&mut h, theme);
        let t = h.state().tokens;
        assert_all(&h, &[x], t.expr_text, &format!("{theme:?} X Position (expression)"));
        assert_all(&h, &[y], t.hot_text, &format!("{theme:?} Y Position (none)"));
    }
}

/// The numbers `prop.set` writes for `c`: the ones under its expression.
fn stored(h: &Harness<'_, EffectcraftApp>, ids: &Ids, c: Checked) -> Vec<f64> {
    h.state().session.active_comp().unwrap().layer(LayerId(ids.layer)).unwrap().props.find(c.uid).unwrap().value.components()
}

/// The number painted in `area`, without its unit.
fn number_in(h: &Harness<'_, EffectcraftApp>, area: Rect) -> f64 {
    let shown = texts(h, area);
    let number = |s: &str| s.trim_matches(|c: char| !c.is_ascii_digit() && c != '-').parse().ok();
    shown.iter().rev().find_map(|(s, _)| number(s)).unwrap_or_else(|| panic!("no number in {shown:?}"))
}

/// Press on `at`, move by `dx` in steps, release.
fn drag_by(h: &mut Harness<'_, EffectcraftApp>, at: Pos2, dx: f32) {
    drag(h, at, at + vec2(dx, 0.0));
}

/// Press on `at`, move to `to` in steps, release.
fn drag(h: &mut Harness<'_, EffectcraftApp>, at: Pos2, to: Pos2) {
    let button = |pos, pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
    for event in [Event::PointerMoved(at), button(at, true)] {
        h.input_mut().events.push(event);
        h.step();
    }
    for k in 1..=4 {
        h.input_mut().events.push(Event::PointerMoved(at.lerp(to, k as f32 / 4.0)));
        h.step();
    }
    h.input_mut().events.push(button(to, false));
    h.run_steps(3);
}

/// Press on `at` and release in the next step: a longer press isn't a click.
fn click(h: &mut Harness<'_, EffectcraftApp>, at: Pos2) {
    for event in [Event::PointerMoved(at)].into_iter().chain([true, false].map(|pressed| Event::PointerButton {
        pos: at,
        button: PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    })) {
        h.input_mut().events.push(event);
        h.step();
    }
    h.run_steps(3);
}

fn press(h: &mut Harness<'_, EffectcraftApp>, key: Key) {
    h.input_mut().events.push(Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE });
    h.run_steps(3);
}

/// #5834: an edit starts from the value under the expression, in every panel. Opening a field and
/// leaving it changes nothing, a typed or scrubbed number changes only its own component, and a
/// scrub back brings the old value back.
#[test]
fn editing_an_expression_driven_value_edits_the_value_under_the_expression() {
    // The host session has the expression runtime.
    let (mut h, ids) = setup_in(effectcraft_host::session());
    for c in ids.driven {
        let (value, expression) = match c.kind {
            Kind::Vector => (json!([100, 50, 0]), "value.length > 2 ? value + [7, 9, 0] : value + [7, 9]"),
            Kind::Angle => (json!(30), "value + 400"),
            Kind::Scalar => (json!(40), "value + 20"),
        };
        h.state_mut().session.execute("prop.set", json!({"layer": ids.layer, "prop": c.uid, "value": value})).unwrap();
        set_expression(&mut h, &ids, c.uid, &json!({"expression": expression}));
    }
    h.run_steps(3);
    for c in ids.driven {
        for panel in c.panels {
            let what = format!("{:?} in {panel}", c.kind);
            let field = format!("{panel}.{}.value{}", c.uid, if c.kind == Kind::Vector { ".0" } else { "" });
            let before = stored(&h, &ids, c);
            // (The degrees end where the value does; Effect Controls' area holds the revolutions too.)
            let at = |h: &Harness<'_, EffectcraftApp>| rect_of(h, &field).right_center() - vec2(8.0, 0.0);

            let readout = number_in(&h, rect_of(&h, &field));
            assert!((readout - before[0]).abs() > 1.0, "{what}: the field shows the result, {readout}, over {before:?}");
            let field_at = at(&h);
            click(&mut h, field_at);
            assert!(h.ctx.egui_wants_keyboard_input(), "{what}: the field is open");
            assert_eq!(number_in(&h, rect_of(&h, &field)), before[0], "{what}: the open field shows the value under the expression");
            press(&mut h, Key::Enter);
            assert_eq!(stored(&h, &ids, c), before, "{what}: opened and left");
            assert_eq!(number_in(&h, rect_of(&h, &field)), readout, "{what}: the result is back");

            let from = at(&h);
            drag_by(&mut h, from, 20.0);
            let scrubbed = stored(&h, &ids, c);
            assert!(scrubbed[0] > before[0] && scrubbed[0] < before[0] + 21.0, "{what}: scrubbed right: {before:?} -> {scrubbed:?}");
            assert_eq!(scrubbed[1..], before[1..], "{what}: the scrub changed one component");
            let from = at(&h);
            drag_by(&mut h, from, -20.0);
            assert!((stored(&h, &ids, c)[0] - before[0]).abs() < 1e-6, "{what}: scrubbed back: {before:?} -> {:?}", stored(&h, &ids, c));

            let field_at = at(&h);
            click(&mut h, field_at);
            assert!(h.ctx.egui_wants_keyboard_input(), "{what}: the field is open");
            h.input_mut().events.push(Event::Text("+5".into()));
            h.step();
            press(&mut h, Key::Enter);
            let typed = stored(&h, &ids, c);
            assert!((typed[0] - before[0] - 5.0).abs() < 1e-6, "{what}: typed +5: {before:?} -> {typed:?}");
            assert_eq!(typed[1..], before[1..], "{what}: the typed step changed one component");
        }
    }
}

/// #5834: Properties shows separated Position in one row. An edit there starts from the values
/// under the expressions of X / Y / Z Position, and an expression left on Position has no say.
#[test]
fn editing_separated_position_in_properties_keeps_the_other_axes() {
    let (mut h, ids) = setup_in(effectcraft_host::session());
    let layer = ids.layer;
    let run = |h: &mut Harness<'_, EffectcraftApp>, id: &str, params: serde_json::Value| {
        h.state_mut().session.execute(id, params).unwrap();
    };
    let path = |name: &str| format!("transform/{name}");
    run(&mut h, "prop.set", json!({"layer": layer, "path": path("position"), "value": [100, 50, 0]}));
    run(&mut h, "prop.setExpression", json!({"layer": layer, "path": path("position"), "expression": "value + [1, 1, 0]"}));
    run(&mut h, "prop.separateDimensions", json!({"layer": layer, "value": true}));
    run(&mut h, "prop.set", json!({"layer": layer, "path": path("positionX"), "value": 70}));
    run(&mut h, "prop.setExpression", json!({"layer": layer, "path": path("positionX"), "expression": "value + 30"}));
    h.run_steps(3);
    let axis = |h: &Harness<'_, EffectcraftApp>, name: &str| {
        let comp = h.state().session.active_comp().unwrap();
        comp.layer(LayerId(layer)).unwrap().transform().unwrap().get(name).unwrap().value.as_f64()
    };
    let position = h.state().session.active_comp().unwrap().layer(LayerId(layer)).unwrap().transform().unwrap().get("position").unwrap().uid;
    let y = axis(&h, "positionY");
    let at = rect_of(&h, &format!("{PROPERTIES}.{position}.value.1")).center();
    drag_by(&mut h, at, 20.0);
    assert!(axis(&h, "positionY") > y, "Y was scrubbed");
    assert_eq!(axis(&h, "positionX"), 70.0, "X keeps the value under its expression");
}

/// #5834: a colour picker opens on the colour under the expression, and a checkbox switches the
/// value under it.
#[test]
fn colours_and_checkboxes_edit_the_value_under_the_expression() {
    let (mut h, ids) = setup_in(effectcraft_host::session());
    let layer = ids.layer;
    h.state_mut().session.execute("effect.removeAll", json!({"layers": [layer]})).unwrap();
    let fill = h.state_mut().session.execute("effect.apply", json!({"layers": [layer], "effect": "Fill"})).unwrap()["effects"][0].as_u64().unwrap();
    let effect = |h: &Harness<'_, EffectcraftApp>, name: &str| {
        let comp = h.state().session.active_comp().unwrap();
        comp.layer(LayerId(layer)).unwrap().props.find_group(fill).unwrap().get(name).unwrap().clone()
    };
    let (color, invert) = (effect(&h, "color"), effect(&h, "invert"));
    let effects = h.state().session.active_comp().unwrap().layer(LayerId(layer)).unwrap().effects().unwrap().uid;
    h.state_mut().ui.timeline.open_groups.extend([effects, fill]);
    let set = json!({"layer": layer, "prop": color.uid, "value": [0.2, 0.4, 0.6, 1.0]});
    h.state_mut().session.execute("prop.set", set).unwrap();
    set_expression(&mut h, &ids, color.uid, &json!({"expression": "[1, 0, 0, 1]"}));
    set_expression(&mut h, &ids, invert.uid, &json!({"expression": "1"}));
    h.run_steps(3);
    for panel in ["effectControls.prop", "timeline.prop"] {
        h.state_mut().session.execute("prop.set", json!({"layer": layer, "prop": invert.uid, "value": false})).unwrap();
        h.run_steps(2);
        let at = rect_of(&h, &format!("{panel}.{}.value", invert.uid)).center();
        click(&mut h, at);
        assert!(effect(&h, "invert").value.as_bool(), "{panel}: the checkbox switches the value under the expression on");

        let at = rect_of(&h, &format!("{panel}.{}.value", color.uid)).center();
        click(&mut h, at);
        let hex = h.get_by_role_and_label(Role::TextInput, "#").value();
        assert_eq!(hex.map(|v| v.to_lowercase()).as_deref(), Some("336699"), "{panel}: the picker opens on the colour under the expression");
        press(&mut h, Key::Escape);
    }
}

/// #5834: a drag across checkboxes gives each value under an expression the state the first one
/// got, whatever the expressions show.
#[test]
fn a_drag_across_checkboxes_sets_the_values_under_the_expressions() {
    let (mut h, ids) = setup_in(effectcraft_host::session());
    let layer = ids.layer;
    h.state_mut().session.execute("effect.removeAll", json!({"layers": [layer]})).unwrap();
    let fills =
        [(); 2].map(|()| h.state_mut().session.execute("effect.apply", json!({"layers": [layer], "effect": "Fill"})).unwrap()["effects"][0].as_u64().unwrap());
    let invert = |h: &Harness<'_, EffectcraftApp>, fill: u64| {
        let comp = h.state().session.active_comp().unwrap();
        comp.layer(LayerId(layer)).unwrap().props.find_group(fill).unwrap().get("invert").unwrap().clone()
    };
    let [driven, plain] = fills.map(|fill| invert(&h, fill).uid);
    let effects = h.state().session.active_comp().unwrap().layer(LayerId(layer)).unwrap().effects().unwrap().uid;
    // Only the two effects are open, so that both checkboxes are in view.
    h.state_mut().ui.timeline.open_groups = [effects, fills[0], fills[1]].into_iter().collect();
    h.set_size(vec2(1600.0, 1600.0));
    set_expression(&mut h, &ids, driven, &json!({"expression": "1"}));
    for panel in [EFFECT_CONTROLS, TIMELINE] {
        for (from, to) in [(driven, plain), (plain, driven)] {
            for prop in [driven, plain] {
                h.state_mut().session.execute("prop.set", json!({"layer": layer, "prop": prop, "value": false})).unwrap();
            }
            h.run_steps(3);
            let at = |prop: u64| rect_of(&h, &format!("{panel}.{prop}.value")).center();
            let (from, to) = (at(from), at(to));
            drag(&mut h, from, to);
            assert_eq!(fills.map(|fill| invert(&h, fill).value.as_bool()), [true, true], "{panel}: dragged from {from:?} to {to:?}");
        }
    }
}
