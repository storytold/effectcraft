//! The colour eyedroppers sample the picture in the Layer panel, as they do in the Composition
//! panel: at any zoom, pan and pixel aspect, whichever control armed them.

use crate::support::{click as click_id, key, settle};
use effectcraft_engine::Session;
use effectcraft_engine::commands::text_edit::layer_doc;
use effectcraft_engine::keyframe::Value as KV;
use effectcraft_engine::project::LayerId;
use effectcraft_ui_egui::EffectcraftApp;
use effectcraft_ui_egui::dock::{self, PanelKind, SplitSize};
use effectcraft_ui_egui::state::{FxPick, TextColorPick, Tool};
use egui::{Event, Key, Modifiers, PointerButton, Pos2, Rect, pos2, vec2};
use egui_kittest::Harness;
use serde_json::json;

const BLACK: [f64; 3] = [0.0; 3];

struct Ids {
    /// The layer open in the Layer panel: red at its left edge to blue at its right.
    ramp: u64,
    /// The Color Control on it that the eyedropper sets.
    color: u64,
    text: u64,
}

fn param(s: &Session, layer: u64, effect: &str, id: &str) -> u64 {
    let comp = s.active_comp().unwrap();
    let fx = comp.layer(LayerId(layer)).unwrap().effects().unwrap();
    fx.groups().find(|g| g.match_id == effect).and_then(|g| g.get(id)).unwrap().uid
}

/// A 320 x 180 comp filled by a ramp layer, whose pixels are `aspect` wide, open in the Layer
/// panel through its Gradient Ramp. The panel shares its frame with the Composition panel, which
/// is hidden behind it, or stands beside it (`beside`).
fn harness(aspect: f64, beside: bool) -> (Harness<'static, EffectcraftApp>, Ids) {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Main", "width": 320, "height": 180, "duration": 2})).unwrap();
    let text = s.execute("layer.newText", json!({"text": "Word", "font": "Inter"})).unwrap()["layer"].as_u64().unwrap();
    let width = 320.0 / aspect;
    let solid = json!({"name": "Ramp", "color": "#ffffff", "width": width, "height": 180, "pixelAspect": aspect});
    let ramp = s.execute("layer.newSolid", solid).unwrap()["layer"].as_u64().unwrap();
    s.execute("effect.apply", json!({"layers": [ramp], "effect": "Gradient Ramp"})).unwrap();
    for (id, value) in
        [("start", json!([0.0, 90.0])), ("end", json!([width, 90.0])), ("startColor", json!([1.0, 0.0, 0.0, 1.0])), ("endColor", json!([0.0, 0.0, 1.0, 1.0]))]
    {
        let prop = param(&s, ramp, "ec.generate.gradientramp", id);
        s.execute("prop.set", json!({"layer": ramp, "prop": prop, "value": value})).unwrap();
    }
    s.execute("effect.apply", json!({"layers": [ramp], "effect": "Color Control"})).unwrap();
    let color = param(&s, ramp, "ec.control.color", "color");
    s.execute("prop.set", json!({"layer": ramp, "prop": color, "value": [0.0, 0.0, 0.0, 1.0]})).unwrap();
    s.state.selected_layers = vec![LayerId(ramp)];
    let mut app = EffectcraftApp::new(s);
    let views = if beside {
        dock::hsplit(SplitSize::FixedSecond(500.0), dock::tabs(&[PanelKind::Composition], 0), dock::tabs(&[PanelKind::Layer], 0))
    } else {
        dock::tabs(&[PanelKind::Composition, PanelKind::Layer], 0)
    };
    app.ui.dock = dock::docked(dock::hsplit(SplitSize::FixedFirst(420.0), dock::tabs(&[PanelKind::EffectControls], 0), views));
    let mut h = Harness::builder().with_size(vec2(1700.0, 1000.0)).with_context_setup(effectcraft_ui_egui::framework::install_headless).build_eframe(|_| app);
    h.run_steps(3);
    let ctx = h.ctx.clone();
    effectcraft_ui_egui::menus::invoke(h.state_mut(), &ctx, "layer.openLayer", json!({"layer": ramp})).unwrap();
    h.state_mut().ui.layer_view = Some(1);
    rendered(&mut h);
    (h, Ids { ramp, color, text })
}

/// Lets the Layer panel's render, which runs off the UI thread, land.
fn rendered(h: &mut Harness<'_, EffectcraftApp>) {
    for _ in 0..20 {
        h.step();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

fn rect(h: &Harness<'_, EffectcraftApp>, id: &str) -> Rect {
    let e = h.state().auto.find(id).unwrap_or_else(|| panic!("no {id}"));
    Rect::from_min_size(pos2(e.rect[0], e.rect[1]), vec2(e.rect[2], e.rect[3]))
}

/// The screen point at `x`, `y` (0..1) of the picture in the Layer panel.
fn at(h: &Harness<'_, EffectcraftApp>, x: f32, y: f32) -> Pos2 {
    let p = rect(h, "layerPanel.canvas").lerp_inside(vec2(x, y));
    assert!(rect(h, "layerPanel.area").contains(p), "{p:?} is on screen");
    p
}

fn click(h: &mut Harness<'_, EffectcraftApp>, pos: Pos2) {
    h.event(Event::PointerMoved(pos));
    h.step();
    for pressed in [true, false] {
        h.event(Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE });
        h.step();
    }
    h.run_steps(2);
}

/// The ramp's colour at `x` (0..1), from a render of the comp it fills.
fn ramp_at(h: &Harness<'_, EffectcraftApp>, x: f64) -> [f64; 3] {
    let s = &h.state().session;
    let p = s.render(s.active_comp_id().unwrap(), s.time(), Default::default()).get((x * 320.0) as i64, 90);
    [p[0] as f64, p[1] as f64, p[2] as f64]
}

fn control(h: &Harness<'_, EffectcraftApp>, x: &Ids) -> [f64; 3] {
    let comp = h.state().session.active_comp().unwrap();
    let KV::Color(c) = comp.layer(LayerId(x.ramp)).unwrap().effects().unwrap().find(x.color).unwrap().value else { panic!("a colour") };
    [c[0], c[1], c[2]]
}

fn assert_near(got: [f64; 3], want: [f64; 3]) {
    assert!(got.iter().zip(want).all(|(g, w)| (g - w).abs() < 0.02), "sampled {got:?}, the picture has {want:?}");
}

fn arm(h: &mut Harness<'_, EffectcraftApp>, x: &Ids) {
    h.state_mut().ui.fx_pick = Some(FxPick { kind: "color".into(), layer: x.ramp, prop: x.color, name: "Color".into() });
    h.step();
}

#[test]
fn an_effect_eyedropper_samples_the_layer_panel_at_any_zoom_pan_and_pixel_aspect() {
    for aspect in [1.0, 2.0] {
        let (mut h, x) = harness(aspect, false);
        // Fit, then magnified and moved, so the same screen point is another pixel.
        for (zoom, pan) in [(None, [0.0, 0.0]), (Some(6.0), [-150.0, 40.0])] {
            h.state_mut().ui.layer_zoom = zoom;
            h.state_mut().ui.layer_pan = pan;
            rendered(&mut h);
            for px in [0.42, 0.58] {
                arm(&mut h, &x);
                let p = at(&h, px, 0.5);
                click(&mut h, p);
                assert!(h.state().ui.fx_pick.is_none(), "the click used the pick up");
                assert_near(control(&h, &x), ramp_at(&h, px as f64));
            }
        }
    }
}

/// The eyedropper has the click whatever the tool: a paint tool must not leave a stroke.
#[test]
fn an_armed_eyedropper_takes_the_click_from_the_paint_and_hand_tools() {
    let (mut h, x) = harness(1.0, false);
    for (tool, px) in [(Tool::Brush, 0.25), (Tool::Hand, 0.75)] {
        h.state_mut().ui.tool = tool;
        let effects =
            |h: &Harness<'_, EffectcraftApp>| h.state().session.active_comp().unwrap().layer(LayerId(x.ramp)).unwrap().effects().unwrap().groups().count();
        let before = effects(&h);
        arm(&mut h, &x);
        let p = at(&h, px, 0.5);
        click(&mut h, p);
        assert_near(control(&h, &x), ramp_at(&h, px as f64));
        assert_eq!(effects(&h), before, "no Paint effect");
    }
}

/// The button beside a colour names the Layer panel too, and its pick samples there.
#[test]
fn the_effect_controls_button_arms_a_pick_that_names_the_layer_panel() {
    let (mut h, x) = harness(1.0, false);
    click_id(&mut h, &format!("effectControls.prop.{}.eyedropper", x.color));
    assert_eq!(h.state().ui.status, "Click in the Composition or Layer panel to sample Color");
    let p = at(&h, 0.75, 0.5);
    click(&mut h, p);
    assert_near(control(&h, &x), ramp_at(&h, 0.75));
    assert!(h.state().ui.status.is_empty());
}

#[test]
fn escape_and_a_click_off_the_picture_leave_the_colour_and_the_selection() {
    let (mut h, x) = harness(1.0, false);
    let selected = h.state().session.state.selected_layers.clone();
    arm(&mut h, &x);
    key(&mut h, Key::Escape, Modifiers::NONE);
    assert!(h.state().ui.fx_pick.is_none(), "Escape cancels while the Composition panel is hidden");
    arm(&mut h, &x);
    let corner = rect(&h, "layerPanel.area").left_bottom() + vec2(4.0, -4.0);
    assert!(!rect(&h, "layerPanel.canvas").contains(corner));
    click(&mut h, corner);
    assert!(h.state().ui.fx_pick.is_none(), "as off the frame in the Composition panel");
    assert_eq!(control(&h, &x), BLACK);
    assert_eq!(h.state().session.state.selected_layers, selected);
}

#[test]
fn a_text_eyedropper_samples_the_layer_panel() {
    let (mut h, x) = harness(1.0, false);
    h.state_mut().ui.text_color_pick = Some(TextColorPick { layer: x.text, field: "fill".into(), range: None, layers: vec![] });
    h.step();
    let p = at(&h, 0.75, 0.5);
    click(&mut h, p);
    assert!(h.state().ui.text_color_pick.is_none());
    let fill = layer_doc(&h.state().session, LayerId(x.text)).unwrap().style_at(0).fill;
    assert_near([fill[0] as f64, fill[1] as f64, fill[2] as f64], ramp_at(&h, 0.75));
}

/// The colour picker's own eyedropper samples either panel when both are on screen, and the press
/// does not close the picker.
#[test]
fn the_colour_pickers_eyedropper_samples_the_layer_panel_beside_the_composition() {
    let (mut h, x) = harness(1.0, true);
    click_id(&mut h, &format!("effectControls.prop.{}.value", x.color));
    for px in [0.8, 0.6] {
        click_id(&mut h, "colorPicker.eyedropper");
        let p = at(&h, px, 0.5);
        click(&mut h, p);
        assert_near(control(&h, &x), ramp_at(&h, px as f64));
        assert!(h.state().auto.find("colorPicker.eyedropper").is_some(), "the picker stays open");
    }
    settle(&mut h);
    click_id(&mut h, "colorPicker.eyedropper");
    // (Clear of the picker, which is over the comp's left half.)
    let comp = effectcraft_ui_egui::panels::viewer::comp_to_screen(&h.ctx, [280.0, 90.0]).unwrap();
    click(&mut h, comp);
    assert_near(control(&h, &x), ramp_at(&h, 0.875));
}

/// A keyer's eyedropper picks from the effect's input: the picture, already keyed, has nothing left
/// to sample there.
#[test]
fn a_keyers_eyedropper_picks_the_effect_input_under_the_pointer() {
    let (mut h, x) = harness(1.0, false);
    let want = ramp_at(&h, 0.75);
    let s = &mut h.state_mut().session;
    s.execute("effect.apply", json!({"layers": [x.ramp], "effect": "Screen Color Key"})).unwrap();
    let prop = s.active_comp().unwrap().layer(LayerId(x.ramp)).unwrap().effects().unwrap().groups().last().and_then(|g| g.get("screenColour")).unwrap().uid;
    // Keyed on a blue near the one picked, not equal to it.
    s.execute("prop.set", json!({"layer": x.ramp, "prop": prop, "value": [0.0, 0.0, 1.0, 1.0]})).unwrap();
    h.state_mut().ui.layer_view = Some(3);
    rendered(&mut h);
    assert!(ramp_at(&h, 0.75).iter().zip(want).any(|(a, b)| (a - b).abs() > 0.05), "the picture is keyed there");
    h.state_mut().ui.fx_pick = Some(FxPick { kind: "color".into(), layer: x.ramp, prop, name: "Screen Colour".into() });
    h.step();
    let p = at(&h, 0.75, 0.5);
    click(&mut h, p);
    let comp = h.state().session.active_comp().unwrap();
    let KV::Color(c) = comp.layer(LayerId(x.ramp)).unwrap().effects().unwrap().find(prop).unwrap().value else { panic!("a colour") };
    assert_near([c[0], c[1], c[2]], want);
}
