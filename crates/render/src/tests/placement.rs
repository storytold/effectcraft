use super::*;
use crate::{EvalCtx, NoFootage, RenderOpts, Renderer};

#[test]
fn stationary_placement_still_follows_a_parent_or_separated_position() {
    let (mut p, cid, mut comp) = setup();
    comp.enable_motion_blur = true;
    let mut parent = solid(&mut p, &comp, [1.0; 3], 10, 10);
    let mut child = solid(&mut p, &comp, [1.0; 3], 10, 10);
    child.switches.motion_blur = true;
    let end = Tick::from_seconds_f64(1.0);
    parent.props.prop_mut("transform/position").unwrap().keys =
        vec![Keyframe::new(Tick::ZERO, Value::Vec3([0.0; 3])), Keyframe::new(end, Value::Vec3([180.0, 0.0, 0.0]))];
    let parent_id = parent.id;
    comp.layers.push(parent);
    let mut x = Ids(&mut p.next_id).prop("positionX", "X Position", Value::Scalar(0.0));
    x.keys = vec![Keyframe::new(Tick::ZERO, Value::Scalar(0.0)), Keyframe::new(end, Value::Scalar(180.0))];

    let r = Renderer::new(&p, &NoFootage, RenderOpts { motion_blur: true, ..Default::default() });
    let ctx = EvalCtx::new(&p, cid, &comp, Tick::from_seconds_f64(0.5));
    let buf = r.layer_source(&ctx, &child).unwrap();
    let samples = |layer: &effectcraft_project::Layer| r.placement(&ctx, layer, &buf).matrices.len();
    crate::layers::WINDOW_MATRICES.set(0);
    assert_eq!(samples(&child), 1);
    assert_eq!(crate::layers::WINDOW_MATRICES.get(), 1, "only the center matrix, no travel probes");
    let overrides = [crate::PropertyOverride {
        layer: child.id,
        prop: child.props.prop("transform/rotation").unwrap().uid,
        value: Value::Scalar(0.0),
        keys: x.keys.clone(),
        font: false,
    }];
    let instance = EvalCtx { property_overrides: &overrides, ..ctx };
    assert!(r.placement(&instance, &child, &buf).matrices.len() > 1);
    child.parent = Some(parent_id);
    assert!(samples(&child) > 1);
    child.parent = None;
    child.props.sub_mut("transform").unwrap().children.push(x.into());
    assert!(samples(&child) > 1);
}

#[test]
fn shutter_distinguishes_placement_from_animated_or_clock_driven_content() {
    let (mut p, cid, mut comp) = setup();
    comp.enable_motion_blur = true;
    let mut shape = build::layer(&mut p, &comp, "shape", LayerSource::Shape, (0, 0), None);
    let mut text = build::layer(&mut p, &comp, "text", LayerSource::Text, (0, 0), None);
    shape.switches.motion_blur = true;
    text.switches.motion_blur = true;
    let keys = vec![Keyframe::new(Tick::ZERO, Value::Scalar(0.0)), Keyframe::new(Tick::from_seconds_f64(1.0), Value::Scalar(90.0))];
    shape.props.prop_mut("transform/rotation").unwrap().keys = keys.clone();
    let mut ids = Ids(&mut p.next_id);
    let mut trim = build::shape_trim(&mut ids, 0.0, 100.0, 0.0);
    trim.prop_mut("end").unwrap().keys = keys;
    let wiggle = build::shape_simple_op(&mut ids, "wiggle").unwrap();
    let selectors = [build::wiggly_selector(&mut ids, "wiggle"), build::expression_selector(&mut ids, "expression")];

    let r = Renderer::new(&p, &NoFootage, RenderOpts { motion_blur: true, ..Default::default() });
    let ctx = EvalCtx::new(&p, cid, &comp, Tick::from_seconds_f64(0.5));
    crate::cache::LAYER_KEYS.set(0);
    assert!(r.content_times(&ctx, &shape).is_none());
    assert!(r.content_times(&ctx, &text).is_none());
    assert_eq!(crate::cache::LAYER_KEYS.get(), 0);
    for op in [trim, wiggle] {
        shape.props.sub_mut("contents").unwrap().children = vec![op.into()];
        assert!(r.content_times(&ctx, &shape).is_some());
    }
    for selector in selectors {
        text.props.sub_mut("text").unwrap().children.push(selector.into());
        assert!(r.content_times(&ctx, &text).is_some());
        text.props.sub_mut("text").unwrap().children.pop();
    }
}
