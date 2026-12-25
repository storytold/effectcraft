//! An effect with mask references shows inside those masks only, and they stop cutting the layer.

use effectcraft_color::Label;
use effectcraft_keyframe::{ShapePath, Value};
use effectcraft_project::build::{self, Ids};
use effectcraft_project::{BitDepth, Comp, GroupKind, ItemId, ItemKind, LayerSource, MaskMode, Node, Project, Solid, effect_masks};
use effectcraft_raster::Image;
use effectcraft_time::{FrameRate, Tick};

use crate::render_frame;

struct Mask {
    rect: ShapePath,
    mode: MaskMode,
    inverted: bool,
    feather: f64,
}

fn rect(x: [f64; 2], mode: MaskMode) -> Mask {
    Mask { rect: ShapePath::rect([(x[0] + x[1]) / 2.0, 50.0], x[1] - x[0], 400.0), mode, inverted: false, feather: 0.0 }
}

const LEFT: i64 = 20;
const MIDDLE: i64 = 100;
const RIGHT: i64 = 180;

/// A blue 200 x 100 solid at 32 bpc with `masks` and a red Fill that references `refs` (places
/// in the mask list), changed by `edit`.
fn project(masks: Vec<Mask>, refs: &[usize], edit: impl FnOnce(&mut effectcraft_project::Layer)) -> (Project, ItemId) {
    let mut p = Project::default();
    p.settings.bit_depth = BitDepth::Bpc32;
    let comp = Comp::new(200, 100, FrameRate::FPS_30, Tick::from_seconds_f64(1.0));
    let cid = p.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(comp.clone().into()));
    let solid = Solid { color: [0.0, 0.0, 1.0], width: 200, height: 100, pixel_aspect: 1.0 };
    let sid = p.add_item("Solid", Label::Red, None, ItemKind::Solid(solid));
    let mut l = build::layer(&mut p, &comp, "Solid", LayerSource::Solid { item: sid }, (200, 100), None);
    let mut next = p.next_id;
    let ids = &mut Ids(&mut next);
    for m in masks {
        let mut g = build::mask(ids, "Mask", m.rect, m.mode, [255, 255, 0]);
        g.get_mut("feather").unwrap().value = Value::Vec2([m.feather; 2]);
        if let GroupKind::Mask { inverted, .. } = &mut g.kind {
            *inverted = m.inverted;
        }
        l.props.sub_mut("masks").unwrap().children.push(Node::Group(g));
    }
    let mut fill = effectcraft_effects::instantiate(effectcraft_effects::lookup("Fill").unwrap(), ids, "Fill", [200.0, 100.0]);
    fill.get_mut("color").unwrap().value = Value::Color([1.0, 0.0, 0.0, 1.0]);
    for r in refs {
        effect_masks::add(&mut fill, ids, *r);
    }
    l.props.sub_mut("effects").unwrap().children.push(fill.into());
    p.next_id = next;
    edit(&mut l);
    p.comp_mut(cid).unwrap().layers.push(l);
    (p, cid)
}

fn render(masks: Vec<Mask>, refs: &[usize]) -> Image {
    let (p, cid) = project(masks, refs, |_| {});
    render_frame(&p, cid, Tick::ZERO, 1.0)
}

/// How much of the red effect shows at `x`; the layer itself must be whole there.
fn effect_at(img: &Image, x: i64) -> f32 {
    let [r, g, b, a] = img.get(x, 50);
    assert!((a - 1.0).abs() < 1e-3, "the layer is not cut at {x}: {:?}", [r, g, b, a]);
    assert!((r + b - 1.0).abs() < 1e-3, "effect and input mix at {x}: {:?}", [r, g, b, a]);
    r
}

fn shows(img: &Image) -> [bool; 3] {
    [LEFT, MIDDLE, RIGHT].map(|x| effect_at(img, x) > 0.5)
}

#[test]
fn a_referenced_mask_limits_the_effect_and_no_longer_cuts_the_layer() {
    let img = render(vec![rect([60.0, 140.0], MaskMode::Add)], &[1]);
    assert_eq!(shows(&img), [false, true, false]);
    // Without the reference the mask cuts the layer, as before.
    let cut = render(vec![rect([60.0, 140.0], MaskMode::Add)], &[]);
    assert_eq!([cut.get(LEFT, 50)[3], cut.get(MIDDLE, 50)[3]], [0.0, 1.0]);
}

#[test]
fn a_mask_no_effect_references_still_cuts_the_layer() {
    let img = render(vec![rect([60.0, 140.0], MaskMode::Add), rect([0.0, 140.0], MaskMode::Add)], &[1]);
    assert_eq!(img.get(RIGHT, 50)[3], 0.0);
    assert_eq!([effect_at(&img, LEFT), effect_at(&img, MIDDLE)], [0.0, 1.0]);
}

#[test]
fn referenced_masks_combine_by_mode_in_the_order_of_the_references() {
    let masks = || vec![rect([0.0, 140.0], MaskMode::Add), rect([60.0, 200.0], MaskMode::Subtract)];
    assert_eq!(shows(&render(masks(), &[1, 2])), [true, false, false]);
    // Subtract first cuts from the whole layer, then Add covers left and middle again.
    assert_eq!(shows(&render(masks(), &[2, 1])), [true, true, false]);
    let inverted = Mask { inverted: true, ..rect([60.0, 140.0], MaskMode::Add) };
    assert_eq!(shows(&render(vec![inverted], &[1])), [true, false, true]);
}

#[test]
fn a_reference_to_nothing_leaves_the_effect_whole() {
    assert_eq!(shows(&render(vec![], &[0])), [true; 3]);
    assert_eq!(shows(&render(vec![rect([60.0, 140.0], MaskMode::None)], &[1])), [true; 3]);
}

#[test]
fn a_feather_mixes_the_effect_with_its_input() {
    let soft = Mask { feather: 40.0, ..rect([100.0, 400.0], MaskMode::Add) };
    let img = render(vec![soft], &[1]);
    let at = [60, 90, 100, 110, 140].map(|x| effect_at(&img, x));
    assert!(at.windows(2).all(|w| w[0] < w[1]) || at[0] == 0.0 && at[1..].windows(2).all(|w| w[0] < w[1]), "{at:?}");
    assert!((at[2] - 0.5).abs() < 0.05, "half on the edge: {at:?}");
}

#[test]
fn an_effect_that_leaves_its_input_s_frame_is_limited_too() {
    // Transform moves the layer 100 px right: inside the mask the moved layer, elsewhere the input.
    let (p, cid) = project(vec![rect([0.0, 100.0], MaskMode::Add)], &[], |l| {
        let mut next = 10_000;
        let ids = &mut Ids(&mut next);
        let fx = l.props.sub_mut("effects").unwrap();
        fx.children.clear();
        let mut g = effectcraft_effects::instantiate(effectcraft_effects::lookup("Transform").unwrap(), ids, "Transform", [200.0, 100.0]);
        g.get_mut("position").unwrap().value = Value::Vec2([200.0, 50.0]);
        effect_masks::add(&mut g, ids, 1);
        fx.children.push(g.into());
    });
    let img = render_frame(&p, cid, Tick::ZERO, 1.0);
    assert_eq!([img.get(LEFT, 50)[3], img.get(RIGHT, 50)[3]], [0.0, 1.0]);
}

#[test]
fn an_adjustment_layer_s_effect_is_limited_where_its_mask_lies_in_the_comp() {
    let (mut p, cid) = project(vec![rect([0.0, 40.0], MaskMode::Add)], &[1], |l| {
        l.switches.adjustment = true;
        // Moved right by 80 px, the mask covers x 80..120.
        l.props.sub_mut("transform").unwrap().get_mut("position").unwrap().value = Value::Vec3([180.0, 50.0, 0.0]);
    });
    let (below, _) = project(vec![], &[], |l| l.props.sub_mut("effects").unwrap().children.clear());
    let mut under = below.items.values().find_map(|i| if let ItemKind::Comp(c) = &i.kind { c.layers.first().cloned() } else { None }).unwrap();
    under.id = effectcraft_project::LayerId(9_999);
    if let Some(sid) = p.items.iter().find_map(|(id, i)| matches!(i.kind, ItemKind::Solid(_)).then_some(*id)) {
        under.source = LayerSource::Solid { item: sid };
    }
    p.comp_mut(cid).unwrap().layers.push(under);
    let img = render_frame(&p, cid, Tick::ZERO, 1.0);
    assert_eq!(shows(&img), [false, true, false]);
}

#[test]
fn a_half_resolution_render_limits_the_effect_in_the_same_place() {
    let (p, cid) = project(vec![rect([60.0, 140.0], MaskMode::Add)], &[1], |_| {});
    let img = render_frame(&p, cid, Tick::ZERO, 0.5);
    assert_eq!([LEFT, MIDDLE, RIGHT].map(|x| img.get(x / 2, 25)[0] > 0.5), [false, true, false]);
}

#[test]
fn a_feather_turns_with_an_adjustment_layer() {
    // Feathered along the layer's x axis only, on a layer turned by 90 degrees.
    let mask = Mask { rect: ShapePath::rect([100.0, 50.0], 40.0, 4000.0), mode: MaskMode::Add, inverted: false, feather: 0.0 };
    let edit = |reference: bool| {
        let (mut p, cid) = project(vec![], &[], |_| {});
        let (mut q, _) = project(vec![Mask { rect: mask.rect.clone(), ..rect([0.0, 1.0], mask.mode) }], if reference { &[1] } else { &[] }, |l| {
            l.id = effectcraft_project::LayerId(9_999);
            l.switches.adjustment = true;
            l.props.sub_mut("transform").unwrap().get_mut("rotation").unwrap().value = Value::Scalar(90.0);
            l.props.sub_mut("masks").unwrap().children[0].as_group_mut().unwrap().get_mut("feather").unwrap().value = Value::Vec2([20.0, 0.0]);
        });
        let below = p.comp_mut(cid).unwrap();
        below.layers[0].props.sub_mut("effects").unwrap().children.clear();
        let top = q.comp_mut(cid).unwrap().layers.remove(0);
        below.layers.insert(0, top);
        render_frame(&p, cid, Tick::ZERO, 1.0)
    };
    // Referenced by the effect or cutting the adjustment, one mask covers the same.
    let (limited, cut) = (edit(true), edit(false));
    for (x, y) in [(100, 25), (100, 30), (100, 35), (100, 50), (60, 30), (140, 35)] {
        assert!((limited.get(x, y)[0] - cut.get(x, y)[0]).abs() < 0.03, "({x}, {y}): {} and {}", limited.get(x, y)[0], cut.get(x, y)[0]);
    }
    assert!((0.3..0.7).contains(&limited.get(100, 30)[0]), "soft across the turned edge");
}
