//! 3D parenting preserves Position and static poses in uniform parent spaces, and parenting
//! between 2D and 3D layers preserves the picture.
use effectcraft_engine::{
    Session,
    geom::{Mat4, Vec3, vec3},
    project::{BitDepth, LayerId},
    raster::Image,
    render::{Backend, EvalCtx, NoFootage, RenderOpts, Renderer},
    time::Tick,
};
use serde_json::{Value, json};
use std::sync::Arc;

fn command(s: &mut Session, id: &str, p: Value) -> Value {
    s.execute(id, p).unwrap()
}
fn set(s: &mut Session, layer: u64, path: &str, value: Value) {
    command(s, "prop.set", json!({"layer":layer,"path":path,"value":value}));
}
fn solid(s: &mut Session, name: &str) -> u64 {
    command(s, "layer.newSolid", json!({"name":name,"width":12,"height":10,"color":[0.8,0.3,0.1]}))["layer"].as_u64().unwrap()
}
fn fixture(three: bool, rotated: bool) -> (Session, u64, u64) {
    let mut s = Session::default();
    command(&mut s, "comp.new", json!({"name":"Synthetic 3D parent","width":64,"height":48,"duration":2,"frameRate":24}));
    Arc::make_mut(&mut s.project).settings.bit_depth = BitDepth::Bpc32;
    let parent = solid(&mut s, "Parent");
    let child = solid(&mut s, "Child");
    command(&mut s, "layer.setSwitch", json!({"layers":[parent],"switch":"video","value":false}));
    if three {
        command(&mut s, "layer.setSwitch", json!({"layers":[parent,child],"switch":"threeD","value":true}));
    }
    set(&mut s, parent, "transform/position", json!([20.0, 14.0, if three { 8.0 } else { 0.0 }]));
    set(&mut s, child, "transform/position", json!([30.0, 25.0, if three { 3.0 } else { 0.0 }]));
    if rotated {
        set(&mut s, parent, "transform/orientation", json!([15.0, -18.0, 23.0]));
        set(&mut s, parent, "transform/rotationX", json!(7.0));
        set(&mut s, parent, "transform/rotationY", json!(-11.0));
        set(&mut s, parent, "transform/rotation", json!(9.0));
        set(&mut s, parent, "transform/scale", json!([120.0, 120.0, 120.0]));
        set(&mut s, child, "transform/orientation", json!([-8.0, 12.0, -13.0]));
        set(&mut s, child, "transform/rotationX", json!(4.0));
        set(&mut s, child, "transform/rotationY", json!(6.0));
        set(&mut s, child, "transform/rotation", json!(-5.0));
    }
    (s, parent, child)
}
fn world(s: &Session, child: u64, t: Tick) -> Mat4 {
    let cid = s.active_comp_id().unwrap();
    let c = s.project.comp(cid).unwrap();
    EvalCtx::new(&s.project, cid, c, t).world_matrix(c.layer(LayerId(child)).unwrap())
}
fn points(m: Mat4) -> [Vec3; 5] {
    [vec3(6.0, 5.0, 0.0), vec3(0.0, 0.0, 0.0), vec3(12.0, 0.0, 0.0), vec3(0.0, 10.0, 0.0), vec3(12.0, 10.0, 0.0)].map(|p| m.apply(p))
}
fn displacement(a: Mat4, b: Mat4) -> f64 {
    points(a).into_iter().zip(points(b)).map(|(a, b)| (a - b).length()).fold(0.0, f64::max)
}
fn cpu(s: &Session, t: Tick) -> Image {
    Renderer::new(&s.project, &NoFootage, RenderOpts { backend: Backend::Cpu, motion_blur: false, ..Default::default() })
        .comp_frame_cpu(s.active_comp_id().unwrap(), t)
}
fn finite_visible(i: &Image) {
    assert_eq!([i.width, i.height], [64, 48]);
    assert!(i.data.iter().flatten().all(|v| v.is_finite()));
    assert!(i.data.iter().any(|p| p[3] > 0.9 && p[0] > 0.2), "synthetic child must be visibly rendered");
}
fn diff(a: &Image, b: &Image) -> f32 {
    assert_eq!([a.width, a.height], [b.width, b.height]);
    a.data.iter().flatten().zip(b.data.iter().flatten()).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max)
}
fn parent(s: &mut Session, child: u64, to: Option<u64>, compensate: bool) {
    command(s, "layer.setParent", json!({"layers":[child],"parent":to,"compensate":compensate}));
}
#[test]
fn parenting_2d_compensation_positive_control() {
    let (mut s, p, c) = fixture(false, false);
    let before = world(&s, c, Tick::ZERO);
    let image = cpu(&s, Tick::ZERO);
    finite_visible(&image);
    let old = s.project.clone();
    let undo = s.history.undo.len();
    parent(&mut s, c, Some(p), true);
    assert!(displacement(before, world(&s, c, Tick::ZERO)) < 1e-9);
    assert!(diff(&image, &cpu(&s, Tick::ZERO)) < 1e-6);
    assert_eq!(s.history.undo.len(), undo + 1);
    let attached = s.project.clone();
    assert!(s.undo());
    assert!(Arc::ptr_eq(&old, &s.project));
    assert!(s.redo());
    assert!(Arc::ptr_eq(&attached, &s.project));
    parent(&mut s, c, None, true);
    assert!(displacement(before, world(&s, c, Tick::ZERO)) < 1e-9);
}
#[test]
fn parenting_3d_explicit_uncompensated_positive_control() {
    let (mut s, p, c) = fixture(true, true);
    let old = world(&s, c, Tick::ZERO);
    let pm = world(&s, p, Tick::ZERO);
    let old_transform = s.active_comp().unwrap().layer(LayerId(c)).unwrap().transform().unwrap().clone();
    parent(&mut s, c, Some(p), false);
    let after = world(&s, c, Tick::ZERO);
    assert!(displacement(pm * old, after) < 1e-9);
    assert!(displacement(old, after) > 1.0, "control must visibly follow its parent");
    assert_eq!(&old_transform, s.active_comp().unwrap().layer(LayerId(c)).unwrap().transform().unwrap());
    assert!(cpu(&s, Tick::ZERO).data.iter().flatten().all(|v| v.is_finite()));
}
#[test]
fn parenting_3d_default_parent_preserves_position_and_cpu_pixels() {
    let (mut s, p, c) = fixture(true, false);
    let before = world(&s, c, Tick::ZERO);
    let image = cpu(&s, Tick::ZERO);
    finite_visible(&image);
    // Omit compensate to exercise the same public default as timeline pick-whip.
    command(&mut s, "layer.setParent", json!({"layers":[c],"parent":p}));
    let out = cpu(&s, Tick::ZERO);
    assert!(out.data.iter().flatten().all(|v| v.is_finite()));
    let motion = displacement(before, world(&s, c, Tick::ZERO));
    let pixels = diff(&image, &out);
    eprintln!("DEFAULT_PARENT motion={motion} pixels={pixels}");
    assert!(motion < 1e-9 && pixels < 1e-6, "3D default parenting must preserve world position and rendered pixels");
}
#[test]
fn parenting_3d_rotated_uniform_parent_preserves_pose() {
    let (mut s, p, c) = fixture(true, true);
    let before = world(&s, c, Tick::ZERO);
    let image = cpu(&s, Tick::ZERO);
    finite_visible(&image);
    parent(&mut s, c, Some(p), true);
    let motion = displacement(before, world(&s, c, Tick::ZERO));
    let out = cpu(&s, Tick::ZERO);
    let pixels = diff(&image, &out);
    eprintln!("ROTATED_PARENT motion={motion} pixels={pixels}");
    assert!(motion < 1e-8 && pixels < 2e-5, "3D rotated uniform parent must preserve child pose");
}
#[test]
fn parenting_3d_unparent_preserves_position() {
    let (mut s, p, c) = fixture(true, false);
    parent(&mut s, c, Some(p), false);
    let before = world(&s, c, Tick::ZERO);
    let image = cpu(&s, Tick::ZERO);
    finite_visible(&image);
    parent(&mut s, c, None, true);
    let motion = displacement(before, world(&s, c, Tick::ZERO));
    let pixels = diff(&image, &cpu(&s, Tick::ZERO));
    eprintln!("UNPARENT motion={motion} pixels={pixels}");
    assert!(motion < 1e-9 && pixels < 1e-6, "3D unparenting must preserve world position");
}
#[test]
fn parenting_3d_animated_position_preserves_authored_keys() {
    let (mut s, p, c) = fixture(true, false);
    for (time, value) in [(0.0, json!([27.0, 22.0, 2.0])), (1.0, json!([35.0, 29.0, 5.0]))] {
        command(&mut s, "prop.addKey", json!({"layer":c,"path":"transform/position","time":time,"value":value}));
    }
    let times = [0.0, 0.25, 0.75, 1.0].map(Tick::from_seconds_f64);
    let before = times.map(|t| world(&s, c, t));
    let undo = s.history.undo.len();
    let old = s.project.clone();
    parent(&mut s, c, Some(p), true);
    let motion = times.into_iter().zip(before).map(|(t, b)| displacement(b, world(&s, c, t))).fold(0.0, f64::max);
    eprintln!("ANIMATED_PARENT motion={motion}");
    assert!(motion < 1e-8, "3D parenting must re-express ordinary Position keys");
    assert_eq!(s.history.undo.len(), undo + 1);
    let attached = s.project.clone();
    assert!(s.undo());
    assert!(Arc::ptr_eq(&old, &s.project));
    assert!(s.redo());
    assert!(Arc::ptr_eq(&attached, &s.project));
}

fn anchor_motion(a: Mat4, b: Mat4) -> f64 {
    (a.apply(vec3(6.0, 5.0, 0.0)) - b.apply(vec3(6.0, 5.0, 0.0))).length()
}
#[test]
fn parenting_3d_rotated_unparent_preserves_anchor() {
    let (mut s, p, c) = fixture(true, true);
    let before = world(&s, c, Tick::ZERO);
    let image = cpu(&s, Tick::ZERO);
    finite_visible(&image);
    parent(&mut s, c, Some(p), true);
    parent(&mut s, c, None, true);
    assert!(anchor_motion(before, world(&s, c, Tick::ZERO)) < 1e-8, "3D rotated unparent must retain the world-space anchor");
}
#[test]
fn parenting_3d_separated_position_preserves_each_axis_and_undo() {
    let (mut s, p, c) = fixture(true, false);
    command(&mut s, "prop.separateDimensions", json!({"layer":c,"value":true}));
    for (name, keys) in [
        ("positionX", vec![(0.0, 27.0), (1.0, 35.0)]),
        ("positionY", vec![(0.0, 22.0), (0.5, 27.0), (1.0, 29.0)]),
        ("positionZ", vec![(0.0, 2.0), (0.25, 3.0), (1.0, 5.0)]),
    ] {
        for (time, value) in keys {
            command(&mut s, "prop.addKey", json!({"layer":c,"path":format!("transform/{name}"),"time":time,"value":value}));
        }
    }
    let times = [0.0, 0.25, 0.5, 0.75, 1.0].map(Tick::from_seconds_f64);
    let before = times.map(|t| world(&s, c, t));
    let old = s.project.clone();
    let undo = s.history.undo.len();
    parent(&mut s, c, Some(p), true);
    let error = times.into_iter().zip(before).map(|(t, b)| displacement(b, world(&s, c, t))).fold(0.0, f64::max);
    eprintln!("SEPARATED_PARENT motion={error}");
    assert!(error < 1e-8, "3D parenting must preserve separated Position animation");
    for name in ["positionX", "positionY", "positionZ"] {
        let a = &old.comp(s.active_comp_id().unwrap()).unwrap().layer(LayerId(c)).unwrap().props.prop(&format!("transform/{name}")).unwrap().keys;
        let b = &s.active_comp().unwrap().layer(LayerId(c)).unwrap().props.prop(&format!("transform/{name}")).unwrap().keys;
        assert_eq!(a.iter().map(|k| k.time).collect::<Vec<_>>(), b.iter().map(|k| k.time).collect::<Vec<_>>(), "parent compensation does not retime axes");
    }
    assert_eq!(s.history.undo.len(), undo + 1);
    let attached = s.project.clone();
    assert!(s.undo());
    assert!(Arc::ptr_eq(&old, &s.project));
    assert!(s.redo());
    assert!(Arc::ptr_eq(&attached, &s.project));
    parent(&mut s, c, None, true);
    for (t, b) in times.into_iter().zip(before) {
        assert!(displacement(b, world(&s, c, t)) < 1e-8);
    }
}
#[test]
fn parenting_3d_position_spatial_tangents_follow_relative_parent_space() {
    let (mut s, p, c) = fixture(true, true);
    for (time, value) in [(0.0, json!([27.0, 22.0, 2.0])), (1.0, json!([35.0, 29.0, 5.0]))] {
        command(&mut s, "prop.addKey", json!({"layer":c,"path":"transform/position","time":time,"value":value}));
    }
    // Generated manual spatial-curve data; temporal interpolation remains linear.
    let cid = s.active_comp_id().unwrap();
    let pr = Arc::make_mut(&mut s.project).comp_mut(cid).unwrap().layer_mut(LayerId(c)).unwrap().props.prop_mut("transform/position").unwrap();
    for key in &mut pr.keys {
        key.spatial_auto = false;
    }
    pr.keys[0].spatial_out = [3.0, 5.0, -1.0];
    pr.keys[1].spatial_in = [-4.0, 2.0, 1.0];
    let tangents = pr.keys.iter().map(|k| (k.spatial_in, k.spatial_out)).collect::<Vec<_>>();
    let relative = world(&s, p, Tick::ZERO).inverse().unwrap();
    let times = [0.0, 0.25, 0.5, 0.75, 1.0].map(Tick::from_seconds_f64);
    let before = times.map(|t| world(&s, c, t));
    parent(&mut s, c, Some(p), true);
    let error = times.into_iter().zip(before).map(|(t, b)| anchor_motion(b, world(&s, c, t))).fold(0.0, f64::max);
    let keys = &s.active_comp().unwrap().layer(LayerId(c)).unwrap().props.prop("transform/position").unwrap().keys;
    let tangent_error = keys
        .iter()
        .zip(tangents)
        .flat_map(|(key, (tin, tout))| [(key.spatial_in, tin), (key.spatial_out, tout)])
        .map(|(after, before)| (Vec3::from(after) - relative.apply_vec(Vec3::from(before))).length())
        .fold(0.0, f64::max);
    eprintln!("SPATIAL_PARENT anchor={error} tangent={tangent_error}");
    assert!(error < 1e-8 && tangent_error < 1e-8, "3D Position spatial tangents must remain relative vectors");
}
#[test]
fn parenting_3d_parent_source_pixel_aspect_is_not_inherited() {
    let (mut s, _, c) = fixture(true, false);
    let p = command(&mut s, "layer.newSolid", json!({"name":"Wide pixels parent","width":12,"height":10,"color":[0.1,0.2,0.3],"pixelAspect":2.0}))["layer"]
        .as_u64()
        .unwrap();
    command(&mut s, "layer.setSwitch", json!({"layers":[p],"switch":"threeD","value":true}));
    command(&mut s, "layer.setSwitch", json!({"layers":[p],"switch":"video","value":false}));
    set(&mut s, p, "transform/position", json!([20.0, 14.0, 8.0]));
    let before = world(&s, c, Tick::ZERO);
    let image = cpu(&s, Tick::ZERO);
    finite_visible(&image);
    parent(&mut s, c, Some(p), true);
    let error = displacement(before, world(&s, c, Tick::ZERO));
    let pixels = diff(&image, &cpu(&s, Tick::ZERO));
    eprintln!("PAR_PARENT motion={error} pixels={pixels}");
    assert!(error < 1e-8 && pixels < 1e-6, "3D children must not inherit parent source pixel aspect");
}

fn rotation_properties(s: &Session, c: u64) -> Vec<effectcraft_engine::project::Property> {
    ["rotationX", "rotationY", "rotation"]
        .map(|name| s.active_comp().unwrap().layer(LayerId(c)).unwrap().props.prop(&format!("transform/{name}")).unwrap().clone())
        .into()
}
fn axis_animation(s: &mut Session, c: u64) {
    for (name, values) in [("rotationX", [-21.0, 35.0]), ("rotationY", [9.0, -30.0]), ("rotation", [12.0, 28.0])] {
        for (time, value) in [(0.0, values[0]), (1.0, values[1])] {
            command(s, "prop.addKey", json!({"layer":c,"path":format!("transform/{name}"),"time":time,"value":value}));
        }
    }
}
#[test]
fn parenting_static_orientation_preserves_nonuniform_child_scale_and_axis_rotation_keys() {
    let (mut s, p, c) = fixture(true, true);
    set(&mut s, c, "transform/scale", json!([83.0, 127.0, 61.0]));
    axis_animation(&mut s, c);
    let rotations = rotation_properties(&s, c);
    let old = s.project.clone();
    let undo = s.history.undo.len();
    let times = [0.0, 0.25, 0.5, 0.75, 1.0].map(Tick::from_seconds_f64);
    let before = times.map(|t| world(&s, c, t));
    let images = times.map(|t| cpu(&s, t));
    for i in &images {
        finite_visible(i);
    }
    parent(&mut s, c, Some(p), true);
    let error = times.into_iter().zip(before).map(|(t, b)| displacement(b, world(&s, c, t))).fold(0.0, f64::max);
    let pixels = times.into_iter().zip(&images).map(|(t, i)| diff(i, &cpu(&s, t))).fold(0.0, f32::max);
    eprintln!("STATIC_AXIS_POSE corners={error} pixels={pixels}");
    assert!(error < 1e-8 && pixels < 2e-5, "static Orientation must preserve pose with nonuniform child Scale and authored axis Rotation animation");
    assert_eq!(rotation_properties(&s, c), rotations, "axis Rotation properties are byte-for-byte authored");
    assert_eq!(s.history.undo.len(), undo + 1);
    let attached = s.project.clone();
    assert!(s.undo());
    assert!(Arc::ptr_eq(&s.project, &old));
    assert!(s.redo());
    assert!(Arc::ptr_eq(&s.project, &attached));
    parent(&mut s, c, None, true);
    for (t, b) in times.into_iter().zip(before) {
        assert!(displacement(b, world(&s, c, t)) < 1e-8);
    }
    assert_eq!(rotation_properties(&s, c), rotations);
}
#[test]
fn parenting_uniform_parent_preserves_animated_eased_scale() {
    use effectcraft_engine::keyframe::{Ease, Interp};
    let (mut s, p, c) = fixture(true, true);
    for (time, value) in [(0.0, json!([80.0, 120.0, 95.0])), (1.0, json!([135.0, 75.0, 150.0]))] {
        command(&mut s, "prop.addKey", json!({"layer":c,"path":"transform/scale","time":time,"value":value}));
    }
    let cid = s.active_comp_id().unwrap();
    let scale = Arc::make_mut(&mut s.project).comp_mut(cid).unwrap().layer_mut(LayerId(c)).unwrap().props.prop_mut("transform/scale").unwrap();
    for key in &mut scale.keys {
        key.in_interp = Interp::Bezier;
        key.out_interp = Interp::Bezier;
        key.in_ease = vec![Ease { speed: 17.0, influence: 0.3 }, Ease { speed: -13.0, influence: 0.6 }, Ease { speed: 7.0, influence: 0.4 }];
        key.out_ease = vec![Ease { speed: 11.0, influence: 0.4 }, Ease { speed: -19.0, influence: 0.2 }, Ease { speed: 13.0, influence: 0.5 }];
    }
    let old_scale = scale.clone();
    let rotations = rotation_properties(&s, c);
    let times = [0.0, 0.25, 0.5, 0.75, 1.0].map(Tick::from_seconds_f64);
    let before = times.map(|t| world(&s, c, t));
    let images = times.map(|t| cpu(&s, t));
    for image in &images {
        finite_visible(image);
    }
    parent(&mut s, c, Some(p), true);
    let error = times.into_iter().zip(before).map(|(t, b)| displacement(b, world(&s, c, t))).fold(0.0, f64::max);
    let pixels = times.into_iter().zip(&images).map(|(t, i)| diff(i, &cpu(&s, t))).fold(0.0, f32::max);
    eprintln!("EASED_SCALE_POSE corners={error} pixels={pixels}");
    assert!(error < 1e-8 && pixels < 2e-5, "uniform parent compensation must preserve animated eased Scale poses");
    assert_eq!(rotation_properties(&s, c), rotations);
    let scale = s.active_comp().unwrap().layer(LayerId(c)).unwrap().props.prop("transform/scale").unwrap();
    assert_eq!(scale.keys.iter().map(|k| k.time).collect::<Vec<_>>(), old_scale.keys.iter().map(|k| k.time).collect::<Vec<_>>());
    for (old, new) in old_scale.keys.iter().zip(&scale.keys) {
        for (old, new) in old.in_ease.iter().chain(&old.out_ease).zip(new.in_ease.iter().chain(&new.out_ease)) {
            assert!((new.speed - old.speed / 1.2).abs() < 1e-9);
            assert_eq!(new.influence, old.influence);
        }
    }
}
#[test]
fn parenting_static_orientation_handles_signed_uniform_scale_and_gimbal_order() {
    let mut max_corners = 0.0f64;
    let mut max_pixels = 0.0f32;
    for factor in [120.0, -120.0] {
        for orientation in [[23.0, 90.0, -37.0], [-41.0, -90.0, 16.0]] {
            let (mut s, p, c) = fixture(true, true);
            set(&mut s, p, "transform/orientation", json!([0.0, 0.0, 0.0]));
            set(&mut s, p, "transform/rotationX", json!(0.0));
            set(&mut s, p, "transform/rotationY", json!(0.0));
            set(&mut s, p, "transform/rotation", json!(42.0));
            set(&mut s, p, "transform/scale", json!([factor, factor, factor]));
            set(&mut s, c, "transform/orientation", json!(orientation));
            set(&mut s, c, "transform/scale", json!([200.0, 160.0, 150.0]));
            let before = world(&s, c, Tick::ZERO);
            let image = cpu(&s, Tick::ZERO);
            assert!(image.data.iter().flatten().all(|v| v.is_finite()));
            assert!(image.data.iter().any(|p| p[3] > 0.05), "gimbal control must render visible pixels");
            let rotations = rotation_properties(&s, c);
            parent(&mut s, c, Some(p), true);
            let error = displacement(before, world(&s, c, Tick::ZERO));
            let pixels = diff(&image, &cpu(&s, Tick::ZERO));
            max_corners = max_corners.max(error);
            max_pixels = max_pixels.max(pixels);
            assert_eq!(rotation_properties(&s, c), rotations);
        }
    }
    eprintln!("SIGNED_GIMBAL_POSE corners={max_corners} pixels={max_pixels}");
    assert!(max_corners < 1e-8 && max_pixels < 2e-5, "static uniform pose must use the existing Euler order including signed scale and gimbal angles");
}

/// A static Orientation just off gimbal lock (Y within 1e-6 degrees of ±90) keeps its world pose
/// under a uniform parent. Recovering Euler angles from the matrix must not lose precision there.
#[test]
fn parenting_static_orientation_is_exact_just_off_gimbal_lock() {
    let mut max_corners = 0.0f64;
    for factor in [120.0, -120.0] {
        for y in [90.0 - 1e-6, -90.0 + 1e-6] {
            let (mut s, p, c) = fixture(true, true);
            set(&mut s, p, "transform/orientation", json!([0.0, 0.0, 0.0]));
            set(&mut s, p, "transform/rotationX", json!(0.0));
            set(&mut s, p, "transform/rotationY", json!(0.0));
            set(&mut s, p, "transform/rotation", json!(42.0));
            set(&mut s, p, "transform/scale", json!([factor, factor, factor]));
            set(&mut s, c, "transform/orientation", json!([23.0, y, -37.0]));
            set(&mut s, c, "transform/scale", json!([200.0, 160.0, 150.0]));
            let before = world(&s, c, Tick::ZERO);
            parent(&mut s, c, Some(p), true);
            max_corners = max_corners.max(displacement(before, world(&s, c, Tick::ZERO)));
        }
    }
    assert!(max_corners < 1e-9, "a static Orientation near gimbal lock must keep its world pose: corners {max_corners}");
}

#[test]
fn parenting_animated_orientation_and_nonuniform_parent_keep_authored_pose_boundary() {
    for animated in [true, false] {
        let (mut s, p, c) = fixture(true, true);
        // A non-uniform parent has no uniform pose to re-express, animated or not.
        set(&mut s, p, "transform/scale", json!([120.0, 100.0, 80.0]));
        if animated {
            for (time, value) in [(0.0, json!([-8.0, 12.0, -13.0])), (1.0, json!([5.0, 18.0, 14.0]))] {
                command(&mut s, "prop.addKey", json!({"layer":c,"path":"transform/orientation","time":time,"value":value}));
            }
        }
        let layer = s.active_comp().unwrap().layer(LayerId(c)).unwrap();
        let orientation = layer.props.prop("transform/orientation").unwrap().clone();
        let scale = layer.props.prop("transform/scale").unwrap().clone();
        let before = world(&s, c, Tick::ZERO);
        parent(&mut s, c, Some(p), true);
        let layer = s.active_comp().unwrap().layer(LayerId(c)).unwrap();
        assert_eq!(layer.props.prop("transform/orientation").unwrap(), &orientation, "unsupported animated Euler/shear receives no blind Orientation rewrite");
        assert_eq!(layer.props.prop("transform/scale").unwrap(), &scale, "unsupported animated Euler/shear receives no blind Scale rewrite");
        assert!(anchor_motion(before, world(&s, c, Tick::ZERO)) < 1e-8, "boundary retains already-proved Position behavior");
        assert!(cpu(&s, Tick::ZERO).data.iter().flatten().all(|v| v.is_finite()));
    }
}

/// Keyed Orientation under a uniform parent is re-expressed at every key, so the child's world pose
/// and pixels stay put at every time along the quaternion arcs between keys.
#[test]
fn parenting_uniform_parent_re_expresses_keyed_orientation() {
    for factor in [120.0, -120.0] {
        let (mut s, p, c) = fixture(true, false);
        set(&mut s, p, "transform/rotation", json!(42.0));
        set(&mut s, p, "transform/scale", json!([factor, factor, factor]));
        for (time, value) in [(0.0, json!([-8.0, 12.0, -13.0])), (1.0, json!([5.0, 18.0, 14.0]))] {
            command(&mut s, "prop.addKey", json!({"layer":c,"path":"transform/orientation","time":time,"value":value}));
        }
        let times = [0.0, 0.25, 0.5, 0.75, 1.0].map(Tick::from_seconds_f64);
        let before = times.map(|t| world(&s, c, t));
        let images = times.map(|t| cpu(&s, t));
        parent(&mut s, c, Some(p), true);
        let error = times.into_iter().zip(before).map(|(t, b)| displacement(b, world(&s, c, t))).fold(0.0, f64::max);
        let pixels = times.into_iter().zip(&images).map(|(t, i)| diff(i, &cpu(&s, t))).fold(0.0, f32::max);
        assert!(error < 1e-8 && pixels < 2e-5, "keyed Orientation under a uniform parent (factor {factor}): corners {error}, pixels {pixels}");
    }
}

/// Position's temporal speed is measured along its spatial path, in parent-space units.
#[test]
fn parenting_uniform_parent_preserves_eased_position_at_quarter_times_and_undo() {
    use effectcraft_engine::keyframe::{Ease, Interp};
    let mut maximum_error = 0.0f64;
    for factor in [100.0, 200.0] {
        let (mut s, p, c) = fixture(true, false);
        set(&mut s, p, "transform/scale", json!([factor, factor, factor]));
        for (time, value) in [(0.0, json!([27.0, 22.0, 2.0])), (1.0, json!([35.0, 29.0, 5.0]))] {
            command(&mut s, "prop.addKey", json!({"layer":c,"path":"transform/position","time":time,"value":value}));
        }
        let cid = s.active_comp_id().unwrap();
        let position = Arc::make_mut(&mut s.project).comp_mut(cid).unwrap().layer_mut(LayerId(c)).unwrap().props.prop_mut("transform/position").unwrap();
        for key in &mut position.keys {
            key.in_interp = Interp::Bezier;
            key.out_interp = Interp::Bezier;
            key.in_ease = vec![Ease { speed: 10.0, influence: 1.0 / 3.0 }];
            key.out_ease = vec![Ease { speed: 10.0, influence: 1.0 / 3.0 }];
            key.auto_bezier = false;
            key.spatial_auto = false;
            key.spatial_in = [0.0; 3];
            key.spatial_out = [0.0; 3];
        }
        let times = [0.0, 0.25, 0.75, 1.0].map(Tick::from_seconds_f64);
        let before = times.map(|t| world(&s, c, t));
        assert!(anchor_motion(before[0], before[1]) > 1.0, "the eased Position fixture must actually move at quarter time");
        let old = s.project.clone();
        let undo = s.history.undo.len();
        // Omit compensate to exercise the public default without depending on the schema-only fix.
        s.execute_checked("layer.setParent", json!({"layers":[c],"parent":p})).unwrap();
        let after = times.map(|t| world(&s, c, t));
        assert!(after.iter().all(|m| m.0.iter().flatten().all(|v| v.is_finite())));
        for i in [0, 3] {
            assert!(anchor_motion(before[i], after[i]) < 1e-8, "parent compensation must preserve the authored Position endpoints");
        }
        for i in [1, 2] {
            let error = anchor_motion(before[i], after[i]);
            maximum_error = maximum_error.max(error);
            eprintln!("EASED_POSITION_PARENT factor={factor} time={} anchor_error={error}", times[i].seconds());
        }
        assert_eq!(s.history.undo.len(), undo + 1, "parent compensation is one undo action");
        let attached = s.project.clone();
        assert!(s.undo());
        assert!(Arc::ptr_eq(&old, &s.project), "Undo restores the exact authored project");
        for (t, expected) in times.into_iter().zip(before) {
            assert!(anchor_motion(expected, world(&s, c, t)) < 1e-8, "Undo restores all sampled world anchors");
        }
        assert!(s.redo());
        assert!(Arc::ptr_eq(&attached, &s.project), "Redo restores the exact compensated project");
        for (t, expected) in times.into_iter().zip(after) {
            assert!(anchor_motion(expected, world(&s, c, t)) < 1e-8, "Redo retains the same compensated samples");
        }
    }
    assert!(maximum_error < 1e-8, "3D uniform parent compensation must preserve eased Position at quarter and three-quarter times");
}

#[test]
fn parenting_camera_to_default_null_preserves_framing() {
    use effectcraft_engine::render::three_d::camera::layer_frame;
    let mut s = Session::default();
    command(&mut s, "comp.new", json!({"name":"Camera","width":640,"height":360,"duration":2,"frameRate":24}));
    let cam = command(&mut s, "layer.newCamera", json!({"name":"Camera 1"}))["layer"].as_u64().unwrap();
    let null = command(&mut s, "layer.newNull", json!({"name":"Null 1"}))["layer"].as_u64().unwrap();
    let frame = |s: &Session| {
        let cid = s.active_comp_id().unwrap();
        let c = s.project.comp(cid).unwrap();
        let ctx = EvalCtx::new(&s.project, cid, c, Tick::ZERO);
        layer_frame(&ctx, c.layer(LayerId(cam)).unwrap())
    };
    let authored = |s: &Session, path: &str| {
        let cid = s.active_comp_id().unwrap();
        s.project.comp(cid).unwrap().layer(LayerId(cam)).unwrap().props.prop(path).unwrap().value.as_vec3()
    };
    let (eye0, fwd0, down0) = frame(&s);
    let (pos0, poi0) = (authored(&s, "transform/position"), authored(&s, "transform/poi"));
    let frame_error = |(a0, b0, c0): (Vec3, Vec3, Vec3), (a1, b1, c1): (Vec3, Vec3, Vec3)| {
        [(a0 - a1).length(), (b0 - b1).length(), (c0 - c1).length()].into_iter().fold(0.0, f64::max)
    };
    let undo = s.history.undo.len();
    parent(&mut s, cam, Some(null), true);
    assert!(frame_error(frame(&s), (eye0, fwd0, down0)) < 1e-9, "the camera frame must not move");
    assert!((authored(&s, "transform/position")[0] - pos0[0]).abs() > 1.0, "position is re-expressed in the null's space");
    assert!((authored(&s, "transform/poi")[0] - poi0[0]).abs() > 1.0, "point of interest follows it");
    assert_eq!(s.history.undo.len(), undo + 1, "parent compensation is one undo action");
    // Unparenting restores the authored transform and the same frame.
    parent(&mut s, cam, None, true);
    assert!(frame_error(frame(&s), (eye0, fwd0, down0)) < 1e-9);
    assert_eq!(authored(&s, "transform/position"), pos0, "unparenting restores position");
    assert_eq!(authored(&s, "transform/poi"), poi0, "unparenting restores point of interest");
}

/// A constant parent rotation preserves the full eased quaternion path, including mixed axes.
#[test]
fn parenting_mixed_axis_eased_orientation_preserves_arcs_and_key_metadata() {
    use effectcraft_engine::keyframe::{Ease, Interp};
    for factor in [120.0, -120.0] {
        let (mut s, p, c) = fixture(true, true);
        set(&mut s, p, "transform/scale", json!([factor, factor, factor]));
        for (time, value) in [(0.0, json!([-35.0, 48.0, 150.0])), (0.7, json!([62.0, -27.0, -145.0])), (1.6, json!([-12.0, 58.0, 70.0]))] {
            command(&mut s, "prop.addKey", json!({"layer":c,"path":"transform/orientation","time":time,"value":value}));
        }
        let cid = s.active_comp_id().unwrap();
        let orientation = Arc::make_mut(&mut s.project).comp_mut(cid).unwrap().layer_mut(LayerId(c)).unwrap().props.prop_mut("transform/orientation").unwrap();
        for key in &mut orientation.keys {
            key.in_interp = Interp::Bezier;
            key.out_interp = Interp::Bezier;
            key.in_ease = vec![Ease { speed: 17.0, influence: 0.3 }];
            key.out_ease = vec![Ease { speed: 11.0, influence: 0.4 }];
        }
        orientation.keys[1].auto_bezier = true;
        let original = orientation.keys.clone();
        let times: Vec<_> = (0..=32).map(|i| Tick::from_seconds_f64(i as f64 * 0.05)).collect();
        let before: Vec<_> = times.iter().map(|&t| world(&s, c, t)).collect();
        let old_project = s.project.clone();
        parent(&mut s, c, Some(p), true);
        let converted = &s.active_comp().unwrap().layer(LayerId(c)).unwrap().props.prop("transform/orientation").unwrap().keys;
        assert_eq!(converted.len(), original.len());
        for (new, old) in converted.iter().zip(&original) {
            let mut metadata = new.clone();
            metadata.value = old.value.clone();
            assert_eq!(&metadata, old, "all authored key metadata must survive");
        }
        // Rotation matrices represent both q and -q identically, so compare transformed geometry
        // rather than Euler representatives or quaternion signs.
        for (&t, &matrix) in times.iter().zip(&before) {
            assert!(displacement(matrix, world(&s, c, t)) < 1e-8, "pose changed at {t:?}, factor {factor}");
        }
        parent(&mut s, c, None, true);
        for (&t, &matrix) in times.iter().zip(&before) {
            assert!(displacement(matrix, world(&s, c, t)) < 1e-8, "unparent changed pose at {t:?}");
        }
        assert!(s.undo());
        assert!(s.undo());
        assert!(Arc::ptr_eq(&old_project, &s.project));
    }
}

/// A hidden parent and a child in a comp of 64×48, each 2D or 3D, with the given transform values.
fn mixed(parent: (bool, &[(&str, Value)]), child: (bool, &[(&str, Value)])) -> (Session, u64, u64) {
    let (mut s, p, c) = fixture(false, false);
    // A triangle, which looks different when it is flipped or upside down.
    command(&mut s, "mask.new", json!({"layer":c,"vertices":[[0, 0], [12, 0], [0, 10]],"closed":true}));
    for (layer, (three, values)) in [(p, parent), (c, child)] {
        command(&mut s, "layer.setSwitch", json!({"layers":[layer],"switch":"threeD","value":three}));
        for (name, value) in values {
            set(&mut s, layer, &format!("transform/{name}"), value.clone());
        }
    }
    (s, p, c)
}

#[test]
fn parenting_between_2d_and_3d_layers_keeps_the_picture() {
    let (flat, deep) = (false, true);
    let (half, half_deep) = (("scale", json!([50.0, 50.0])), ("scale", json!([50.0, 50.0, 50.0])));
    let turned = ("rotation", json!(30.0));
    for (name, parent_is, parent_values, child_is, child_values) in [
        ("2D under a 3D parent as created", deep, vec![], flat, vec![]),
        ("2D under a smaller, turned 3D parent", deep, vec![half_deep, turned.clone()], flat, vec![("rotation", json!(20.0))]),
        ("2D under a tilted 3D parent", deep, vec![("rotationY", json!(40.0))], flat, vec![]),
        ("3D under a smaller, turned 2D parent", flat, vec![half.clone(), turned], deep, vec![("rotation", json!(20.0))]),
        ("3D, tilted, under a smaller 2D parent", flat, vec![half], deep, vec![("rotationY", json!(30.0))]),
        ("3D under a smaller, mirrored 2D parent", flat, vec![("scale", json!([-50.0, 50.0]))], deep, vec![("rotation", json!(20.0))]),
        ("3D under a 3D parent of other proportions", deep, vec![("scale", json!([50.0, 80.0, 120.0]))], deep, vec![("position", json!([30.0, 25.0, 3.0]))]),
        (
            "3D, tilted about a point off its plane, under such a parent",
            deep,
            vec![("scale", json!([50.0, 80.0, 120.0]))],
            deep,
            vec![("rotationY", json!(30.0)), ("anchor", json!([6.0, 5.0, 20.0]))],
        ),
    ] {
        let (mut s, p, c) = mixed((parent_is, &parent_values), (child_is, &child_values));
        let before = cpu(&s, Tick::ZERO);
        finite_visible(&before);
        parent(&mut s, c, Some(p), true);
        let linked = diff(&before, &cpu(&s, Tick::ZERO));
        parent(&mut s, c, None, true);
        let unlinked = diff(&before, &cpu(&s, Tick::ZERO));
        assert!(linked < 2e-5 && unlinked < 2e-5, "{name}: pixels differ by {linked} once linked, by {unlinked} once unlinked again");
    }
}

/// A 3D parent turned by 90° has no width: a 2D layer can't be seen under it, so its values stay
/// as they are instead of growing without end. 3D layers linked with it still keep their place.
#[test]
fn parenting_to_an_edge_on_3d_parent_leaves_2d_layers_as_authored() {
    let edge_on = [("rotationY", json!(90.0))];
    let (mut s, p, c) = mixed((true, &edge_on), (false, &[]));
    let deep = solid(&mut s, "Deep");
    command(&mut s, "layer.setSwitch", json!({"layers":[deep],"switch":"threeD","value":true}));
    let transform = |s: &Session| s.active_comp().unwrap().layer(LayerId(c)).unwrap().transform().unwrap().clone();
    let (authored, before) = (transform(&s), world(&s, deep, Tick::ZERO));
    command(&mut s, "layer.setParent", json!({"layers":[c, deep],"parent":p}));
    assert_eq!(transform(&s), authored, "linked");
    assert!(displacement(before, world(&s, deep, Tick::ZERO)) < 1e-9);
    parent(&mut s, c, None, true);
    assert_eq!(transform(&s), authored, "unlinked again");
}

/// Nothing shows under a 2D parent with a Scale of 0, and unlinking doesn't change that.
#[test]
fn unparenting_from_a_2d_parent_without_a_size_keeps_a_2d_layer_hidden() {
    for scale in [[0.0, 100.0], [100.0, 0.0], [0.0, 0.0]] {
        let (mut s, p, c) = mixed((false, &[]), (false, &[("rotation", json!(20.0))]));
        parent(&mut s, c, Some(p), true);
        set(&mut s, p, "transform/scale", json!(scale));
        let before = cpu(&s, Tick::ZERO);
        parent(&mut s, c, None, true);
        assert!(diff(&before, &cpu(&s, Tick::ZERO)) < 1e-6, "{scale:?}");
        assert!(world(&s, c, Tick::ZERO).0.iter().flatten().all(|v| v.is_finite()));
        assert_eq!(command(&mut s, "prop.get", json!({"layer":c,"path":"transform/rotation"}))["value"], json!(20.0), "{scale:?}");
    }
}

/// A camera has no source whose pixels could stretch it, however wide the comp's pixels are.
#[test]
fn parenting_to_a_camera_in_a_comp_of_wide_pixels_keeps_the_picture() {
    for three in [false, true] {
        let (mut s, _, c) = mixed((false, &[]), (three, &[]));
        command(&mut s, "comp.settings", json!({"pixelAspect":2.0}));
        let camera = command(&mut s, "layer.newCamera", json!({"name":"Camera"}))["layer"].as_u64().unwrap();
        let before = cpu(&s, Tick::ZERO);
        finite_visible(&before);
        parent(&mut s, c, Some(camera), true);
        assert!(diff(&before, &cpu(&s, Tick::ZERO)) < 2e-5, "3D: {three}");
    }
}

/// Children follow a layer without the stretch that its source's wide pixels give it.
#[test]
fn parenting_to_a_layer_with_wide_pixels_keeps_a_2d_layer_as_wide_as_it_is() {
    let (mut s, _, c) = mixed((false, &[]), (false, &[]));
    let wide =
        command(&mut s, "layer.newSolid", json!({"name":"Wide","width":12,"height":10,"pixelAspect":2.0,"color":[0.0,0.0,0.0]}))["layer"].as_u64().unwrap();
    command(&mut s, "layer.setSwitch", json!({"layers":[wide],"switch":"video","value":false}));
    let before = cpu(&s, Tick::ZERO);
    finite_visible(&before);
    parent(&mut s, c, Some(wide), true);
    assert!(diff(&before, &cpu(&s, Tick::ZERO)) < 1e-6);
}

/// Scale can have one ease for all three axes. Under such a parent they no longer share a speed.
#[test]
fn parenting_to_a_parent_of_other_proportions_keeps_an_eased_scale_at_quarter_times() {
    use effectcraft_engine::keyframe::{Ease, Interp};
    let (mut s, p, c) = mixed((true, &[("scale", json!([50.0, 80.0, 125.0]))]), (true, &[]));
    for (time, value) in [(0.0, json!([60.0, 60.0, 60.0])), (1.0, json!([140.0, 140.0, 140.0]))] {
        command(&mut s, "prop.addKey", json!({"layer":c,"path":"transform/scale","time":time,"value":value}));
    }
    let cid = s.active_comp_id().unwrap();
    let scale = Arc::make_mut(&mut s.project).comp_mut(cid).unwrap().layer_mut(LayerId(c)).unwrap().props.prop_mut("transform/scale").unwrap();
    for key in &mut scale.keys {
        (key.in_interp, key.out_interp) = (Interp::Bezier, Interp::Bezier);
        key.in_ease = vec![Ease { speed: 20.0, influence: 0.5 }];
        key.out_ease = vec![Ease { speed: 20.0, influence: 0.5 }];
    }
    let depth = |m: Mat4| m.apply_vec(vec3(0.0, 0.0, 1.0));
    let times = [0.0, 0.25, 0.5, 0.75, 1.0].map(Tick::from_seconds_f64);
    let before = times.map(|t| world(&s, c, t));
    parent(&mut s, c, Some(p), true);
    for (t, before) in times.into_iter().zip(before) {
        let after = world(&s, c, t);
        let error = displacement(before, after).max((depth(before) - depth(after)).length());
        assert!(error < 1e-8, "at {t:?}: {error}");
    }
}

const QUARTERS: [f64; 5] = [0.0, 0.25, 0.5, 0.75, 1.0];

/// Keys with the same speed on both sides of each.
fn paced(s: &mut Session, layer: u64, path: &str, keys: &[(f64, Value)], speed: f64) {
    for (time, value) in keys {
        command(s, "prop.addKey", json!({"layer":layer,"path":path,"time":time,"value":value}));
    }
    let uid = command(s, "prop.get", json!({"layer":layer,"path":path}))["uid"].clone();
    let selected: Vec<Value> = keys.iter().map(|(time, _)| json!({"layer":layer,"prop":uid,"time":time})).collect();
    command(s, "keys.select", json!({"keys":selected}));
    command(s, "keys.velocity", json!({"inSpeed":speed,"inInfluence":40.0,"outSpeed":speed,"outInfluence":40.0}));
}

/// Straight lines between the Position keys at `times`.
fn straight(s: &mut Session, layer: u64, times: &[f64]) {
    for time in times {
        command(s, "keys.setSpatialTangents", json!({"layer":layer,"path":"transform/position","time":time,"in":[0, 0, 0],"out":[0, 0, 0]}));
    }
}

/// Position keys with a path that is bent between them.
fn bent(s: &mut Session, layer: u64) {
    paced(s, layer, "transform/position", &[(0.0, json!([14.0, 30.0, 0.0])), (1.0, json!([50.0, 30.0, 0.0]))], 10.0);
    command(s, "keys.setSpatialTangents", json!({"layer":layer,"path":"transform/position","time":0.0,"out":[6.0, -24.0, 0.0]}));
    command(s, "keys.setSpatialTangents", json!({"layer":layer,"path":"transform/position","time":1.0,"in":[-6.0, -24.0, 0.0]}));
}

/// Separate X and Y Position, each with keys of its own speed.
fn separate(s: &mut Session, layer: u64) {
    command(s, "prop.separateDimensions", json!({"layer":layer}));
    paced(s, layer, "transform/positionX", &[(0.0, json!(14.0)), (1.0, json!(50.0))], 10.0);
    paced(s, layer, "transform/positionY", &[(0.0, json!(12.0)), (1.0, json!(36.0))], 60.0);
}

fn mute(s: &mut Session, layer: u64, path: &str, time: f64) {
    let uid = command(s, "prop.get", json!({"layer":layer,"path":path}))["uid"].clone();
    command(s, "keys.select", json!({"keys":[{"layer":layer,"prop":uid,"time":time}]}));
    command(s, "keys.setMuted", json!({}));
}

fn along_its_path(s: &mut Session, layer: u64) {
    command(s, "layer.autoOrient", json!({"layers":[layer],"mode":"alongPath"}));
}

#[test]
fn parenting_keeps_the_picture_of_a_moving_layer_at_every_time() {
    let (flat, deep) = (false, true);
    let turned = ("rotation", json!(30.0));
    let (half, half_deep) = (("scale", json!([50.0, 50.0])), ("scale", json!([50.0, 50.0, 50.0])));
    let flipped = ("scale", json!([-100.0, 100.0]));
    let cases: [(&str, bool, Vec<(&str, Value)>, fn(&mut Session, u64)); 10] = [
        ("a bent path", flat, vec![half.clone(), turned.clone()], bent),
        ("Position keys with a speed, under other proportions", flat, vec![("scale", json!([50.0, 80.0]))], |s, c| {
            // Two straight parts, the first mostly level and the second mostly upright.
            paced(s, c, "transform/position", &[(0.0, json!([14.0, 12.0])), (0.4, json!([44.0, 16.0])), (1.0, json!([50.0, 36.0]))], 10.0);
            straight(s, c, &[0.0, 0.4, 1.0]);
        }),
        ("Scale keys with a speed", flat, vec![half.clone()], |s, c| {
            paced(s, c, "transform/scale", &[(0.0, json!([50.0, 50.0])), (1.0, json!([200.0, 200.0]))], 30.0);
        }),
        ("Rotation keys with a speed, under a flipped parent", flat, vec![flipped.clone(), turned.clone()], |s, c| {
            paced(s, c, "transform/rotation", &[(0.0, json!(20.0)), (1.0, json!(110.0))], 30.0);
        }),
        ("separate X and Y Position, under other proportions", flat, vec![("scale", json!([50.0, 80.0]))], separate),
        ("separate X and Y Position in 3D", deep, vec![half_deep], separate),
        ("along a bent path", flat, vec![half, turned.clone()], |s, c| {
            bent(s, c);
            along_its_path(s, c);
        }),
        ("turned against a bent path, under a flipped parent", flat, vec![flipped, turned], |s, c| {
            bent(s, c);
            along_its_path(s, c);
            set(s, c, "transform/rotation", json!(20.0));
        }),
        ("along a bent path in 3D, under other proportions", deep, vec![("scale", json!([50.0, 50.0, 100.0]))], |s, c| {
            bent(s, c);
            along_its_path(s, c);
        }),
        ("along a bent path in 3D, under a flipped parent", deep, vec![("scale", json!([-100.0, 100.0, 100.0]))], |s, c| {
            bent(s, c);
            along_its_path(s, c);
        }),
    ];
    for (name, three, parent_values, animate) in cases {
        let (mut s, p, c) = mixed((three, &parent_values), (three, &[]));
        animate(&mut s, c);
        let picture = |s: &Session| QUARTERS.map(|t| cpu(s, Tick::from_seconds_f64(t)));
        let before = picture(&s);
        before.iter().for_each(finite_visible);
        let worst = |s: &Session| before.iter().zip(&picture(s)).map(|(a, b)| diff(a, b)).fold(0.0, f32::max);
        parent(&mut s, c, Some(p), true);
        let linked = worst(&s);
        parent(&mut s, c, None, true);
        let unlinked = worst(&s);
        assert!(linked < 1e-4 && unlinked < 1e-4, "{name}: pixels differ by {linked} once linked, by {unlinked} once unlinked again");
    }
}

/// The outer sides of the first and the last key have no part of the path to measure yet.
#[test]
fn parenting_scales_the_speeds_at_both_ends_of_a_path() {
    let (mut s, p, c) = mixed((false, &[("scale", json!([50.0, 50.0]))]), (false, &[]));
    bent(&mut s, c);
    parent(&mut s, c, Some(p), true);
    let position = s.active_comp().unwrap().layer(LayerId(c)).unwrap().props.prop("transform/position").unwrap();
    let speeds: Vec<f64> = position.keys.iter().flat_map(|key| key.in_ease.iter().chain(&key.out_ease)).map(|ease| ease.speed).collect();
    assert!(!speeds.is_empty() && speeds.iter().all(|speed| (speed - 20.0).abs() < 1e-9), "{speeds:?}");
}

/// A muted key is no part of the path, so the part that the layer does cover gives the speed.
#[test]
fn parenting_scales_speeds_by_the_path_without_its_muted_keys() {
    let (mut s, p, c) = mixed((false, &[("scale", json!([50.0, 100.0]))]), (false, &[]));
    paced(&mut s, c, "transform/position", &[(0.0, json!([0.0, 0.0])), (0.5, json!([0.0, 40.0])), (1.0, json!([40.0, 0.0]))], 10.0);
    straight(&mut s, c, &[0.0, 0.5, 1.0]);
    mute(&mut s, c, "transform/position", 0.5);
    parent(&mut s, c, Some(p), true);
    let position = s.active_comp().unwrap().layer(LayerId(c)).unwrap().props.prop("transform/position").unwrap();
    let speeds = [&position.keys[0].out_ease, &position.keys[2].in_ease].map(|side| side[0].speed);
    assert!(speeds.iter().all(|speed| (speed - 20.0).abs() < 1e-9), "{speeds:?}");
}

/// The motion doesn't show the value of a muted key, which is still there to be unmuted.
#[test]
fn parenting_keeps_the_value_of_a_muted_key_of_a_separate_axis() {
    let (mut s, p, c) = mixed((false, &[("scale", json!([50.0, 50.0]))]), (false, &[]));
    command(&mut s, "prop.separateDimensions", json!({"layer":c}));
    paced(&mut s, c, "transform/positionX", &[(0.0, json!(10.0)), (0.5, json!(50.0)), (1.0, json!(10.0))], 10.0);
    mute(&mut s, c, "transform/positionX", 0.5);
    parent(&mut s, c, Some(p), true);
    parent(&mut s, c, None, true);
    let keys = &s.active_comp().unwrap().layer(LayerId(c)).unwrap().props.prop("transform/positionX").unwrap().keys;
    let values: Vec<f64> = keys.iter().map(|key| key.value.as_f64()).collect();
    assert!(values.iter().zip([10.0, 50.0, 10.0]).all(|(a, b)| (a - b).abs() < 1e-9), "{values:?}");
}

/// Under a parent turned by 90° each axis follows the other one, which can be eased another way.
#[test]
fn separate_axes_keep_their_eases_through_a_turned_parent() {
    let (mut s, p, c) = mixed((false, &[("rotation", json!(90.0))]), (false, &[]));
    separate(&mut s, c);
    let eases = |s: &Session| {
        let tr = s.active_comp().unwrap().layer(LayerId(c)).unwrap().transform().unwrap().clone();
        ["positionX", "positionY"].map(|axis| tr.get(axis).unwrap().keys.iter().map(|key| (key.in_ease.clone(), key.out_ease.clone())).collect::<Vec<_>>())
    };
    let authored = eases(&s);
    parent(&mut s, c, Some(p), true);
    parent(&mut s, c, None, true);
    assert_eq!(eases(&s), authored);
}

#[test]
fn parenting_keeps_the_number_of_turns_of_a_layer() {
    let (mut s, p, c) = mixed((false, &[("scale", json!([50.0, 50.0])), ("rotation", json!(30.0))]), (false, &[("rotation", json!(750.0))]));
    parent(&mut s, c, Some(p), true);
    let rotation = command(&mut s, "prop.get", json!({"layer":c,"path":"transform/rotation"}))["value"].as_f64().unwrap();
    assert!((rotation - 720.0).abs() < 1e-9, "{rotation}");
}

/// Width and height change places for a layer turned by 90°.
#[test]
fn parenting_a_layer_turned_by_a_right_angle_keeps_its_proportions() {
    for (three, narrow) in [(false, ("scale", json!([50.0, 80.0]))), (true, ("rotationY", json!(60.0)))] {
        let (mut s, p, c) = mixed((three, &[narrow]), (false, &[("rotation", json!(90.0))]));
        let before = cpu(&s, Tick::ZERO);
        finite_visible(&before);
        parent(&mut s, c, Some(p), true);
        assert!(diff(&before, &cpu(&s, Tick::ZERO)) < 2e-5, "3D parent: {three}");
    }
}

/// A parent of other proportions skews a layer turned against it, which no Rotation and Scale can
/// say. The layer still isn't turned to the other side.
#[test]
fn a_flipped_parent_that_skews_a_layer_leaves_it_turned_the_same_way() {
    let (mut s, p, c) = mixed((false, &[("scale", json!([-50.0, 80.0]))]), (false, &[("rotation", json!(20.0))]));
    parent(&mut s, c, Some(p), true);
    let m = world(&s, c, Tick::ZERO);
    let (x, y) = (m.apply_vec(vec3(1.0, 0.0, 0.0)), m.apply_vec(vec3(0.0, 1.0, 0.0)));
    let turned = [x.y.atan2(x.x), (-y.x).atan2(y.y)].map(f64::to_degrees);
    assert!(turned.iter().all(|degrees| (10.0..35.0).contains(degrees)), "{turned:?}");
}

/// Linking and unlinking cancel out there too, whatever the current time is.
#[test]
fn unparenting_a_skewed_layer_at_another_time_restores_its_keys() {
    let (mut s, p, c) = mixed((false, &[("scale", json!([-50.0, 80.0])), ("rotation", json!(30.0))]), (false, &[]));
    paced(&mut s, c, "transform/rotation", &[(0.0, json!(20.0)), (1.0, json!(110.0))], 30.0);
    let values = |s: &Session| {
        let tr = s.active_comp().unwrap().layer(LayerId(c)).unwrap().transform().unwrap().clone();
        ["position", "rotation", "scale"].map(|name| {
            let pr = tr.get(name).unwrap();
            std::iter::once(&pr.value).chain(pr.keys.iter().map(|key| &key.value)).flat_map(|value| value.as_vec3()).collect::<Vec<_>>()
        })
    };
    let authored = values(&s);
    parent(&mut s, c, Some(p), true);
    command(&mut s, "time.set", json!({"time":1.0}));
    parent(&mut s, c, None, true);
    for (a, b) in authored.iter().flatten().zip(values(&s).iter().flatten()) {
        assert!((a - b).abs() < 1e-9, "{authored:?} became {:?}", values(&s));
    }
}

#[test]
fn a_layer_along_its_path_still_points_along_it_under_a_parent_that_skews_it() {
    let (mut s, p, c) = mixed((false, &[("scale", json!([50.0, 80.0])), ("rotation", json!(30.0))]), (false, &[]));
    paced(&mut s, c, "transform/position", &[(0.0, json!([14.0, 12.0])), (1.0, json!([50.0, 36.0]))], 10.0);
    along_its_path(&mut s, c);
    parent(&mut s, c, Some(p), true);
    let x = world(&s, c, Tick::from_seconds_f64(0.5)).apply_vec(vec3(1.0, 0.0, 0.0));
    assert!((x.y / x.x - 24.0 / 36.0).abs() < 1e-6, "{x:?}");
}
