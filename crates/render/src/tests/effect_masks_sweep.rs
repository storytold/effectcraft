//! Every effect that draws can be limited to masks.

use effectcraft_color::Label;
use effectcraft_keyframe::{ShapePath, Value};
use effectcraft_project::build::{self, Ids};
use effectcraft_project::{BitDepth, Comp, ItemKind, LayerSource, MaskMode, Node, ParamUi, Project, PropGroup, Solid, effect_masks};
use effectcraft_raster::Image;
use effectcraft_time::{FrameRate, Tick};

use crate::render_frame;

/// Move every number away from its default, `by` of its slider's range (many effects do nothing
/// at their defaults).
fn push(g: &mut PropGroup, by: f64) {
    for c in &mut g.children {
        match c {
            Node::Group(g) => push(g, by),
            Node::Prop(p) => match (&p.value, &p.ui) {
                (Value::Scalar(v), ParamUi::Slider { min, max, slider_min, slider_max, .. }) => {
                    let to = v + (slider_max - slider_min) * by;
                    p.value = Value::Scalar(if to > *slider_max { v - (slider_max - slider_min) * by } else { to }.clamp(*min, *max));
                }
                (Value::Scalar(v), ParamUi::Angle) => p.value = Value::Scalar(v + 360.0 * by),
                (Value::Scalar(v), ParamUi::Percent) => p.value = Value::Scalar(v * (1.0 - by) + 100.0 * by),
                (Value::Bool(b), _) if by > 0.4 => p.value = Value::Bool(!b),
                (Value::Enum(e), ParamUi::Popup { options }) if by > 0.4 => p.value = Value::Enum((e + 1) % options.len().max(1) as u32),
                (Value::Vec2(v), _) => p.value = Value::Vec2([v[0] + 96.0 * by, v[1] - 64.0 * by]),
                _ => {}
            },
        }
    }
}

fn frame(effect: Option<&'static effectcraft_effects::EffectSpec>, by: f64, limited: bool) -> Image {
    let mut p = Project::default();
    p.settings.bit_depth = BitDepth::Bpc32;
    let comp = Comp::new(96, 64, FrameRate::FPS_30, Tick::from_seconds_f64(4.0));
    let cid = p.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(comp.clone().into()));
    let solid = Solid { color: [0.2, 0.5, 0.8], width: 96, height: 64, pixel_aspect: 1.0 };
    let sid = p.add_item("Solid", Label::Red, None, ItemKind::Solid(solid));
    let mut l = build::layer(&mut p, &comp, "Solid", LayerSource::Solid { item: sid }, (96, 64), None);
    let mut next = p.next_id;
    let ids = &mut Ids(&mut next);
    // Something to work on below the effect under test: colours, edges and a soft transparent part.
    let mut make = |name: &str, set: &[(&str, Value)]| {
        let mut g = effectcraft_effects::instantiate(effectcraft_effects::lookup(name).unwrap(), ids, name, [96.0, 64.0]);
        for (id, v) in set {
            g.get_mut(id).unwrap_or_else(|| panic!("{name} has no {id}")).value = v.clone();
        }
        g
    };
    let mut stack = vec![
        make("4-Color Gradient", &[]),
        make("Checkerboard", &[("color", Value::Color([0.05, 0.1, 0.0, 1.0])), ("opacity", Value::Scalar(60.0)), ("blendingMode", Value::Enum(1))]),
        make("Linear Wipe", &[("completion", Value::Scalar(35.0)), ("angle", Value::Scalar(0.0)), ("feather", Value::Scalar(20.0))]),
    ];
    if let Some(spec) = effect {
        let mut g = effectcraft_effects::instantiate(spec, ids, "Fx", [96.0, 64.0]);
        push(&mut g, by);
        stack.push(g);
    }
    let masks = l.props.sub_mut("masks").unwrap();
    let mode = if limited { MaskMode::Add } else { MaskMode::None };
    masks.children.push(Node::Group(build::mask(ids, "Mask 1", ShapePath::rect([24.0, 32.0], 48.0, 400.0), mode, [255, 255, 0])));
    if limited {
        effect_masks::add(stack.last_mut().unwrap(), ids, 1);
    }
    for g in stack {
        l.props.sub_mut("effects").unwrap().children.push(g.into());
    }
    p.next_id = next;
    p.comp_mut(cid).unwrap().layers.push(l);
    render_frame(&p, cid, Tick::from_seconds_f64(2.0), 1.0)
}

/// The largest difference between two frames over columns `x`.
fn differ(a: &Image, b: &Image, x: std::ops::Range<i64>) -> f32 {
    let mut d = 0.0f32;
    for y in 0..64 {
        for x in x.clone() {
            for (p, q) in a.get(x, y).into_iter().zip(b.get(x, y)) {
                // (`max` alone would pass over a NaN)
                let e = (p - q).abs();
                d = if e.is_nan() { f32::INFINITY } else { d.max(e) };
            }
        }
    }
    d
}

#[test]
fn every_effect_shows_inside_its_mask_only() {
    let plain = frame(None, 0.0, false);
    let (mut tried, mut unseen, mut wrong) = (0, vec![], vec![]);
    for spec in effectcraft_effects::all().into_iter().filter(|s| effectcraft_effects::takes_masks(s.id)) {
        tried += 1;
        let mut seen = false;
        for by in [0.0, 0.2, 0.45] {
            let (full, limited) = (frame(Some(spec), by, false), frame(Some(spec), by, true));
            seen |= differ(&full, &plain, 0..48) > 0.01;
            let (inside, outside) = (differ(&limited, &full, 0..48), differ(&limited, &plain, 48..96));
            // An effect that renders another frame size is resampled to the layer's pixels.
            let resized = spec.params.iter().any(|p| p.id == "outputFrameWidth") && by > 0.0;
            if inside > if resized { 0.02 } else { 1e-3 } || outside > 1e-3 {
                wrong.push(format!("{} at {by} (inside {inside}, outside {outside})", spec.name));
            }
        }
        if !seen {
            unseen.push(spec.name);
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
    assert!(unseen.len() * 3 < tried, "most effects have to do something here: {unseen:?}");
}
