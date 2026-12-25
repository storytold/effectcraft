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
