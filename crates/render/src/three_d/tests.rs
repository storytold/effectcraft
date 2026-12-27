use effectcraft_color::Label;
use effectcraft_geom::{Vec3, vec3};
use effectcraft_keyframe::Value;
use effectcraft_project::build;
use effectcraft_project::{Comp, ItemId, ItemKind, Layer, LayerSource, LightKind, Project, Solid};
use effectcraft_time::{FrameRate, Tick};

use super::camera::{Rig, View3D, default_view_cam, orientation_for};
use super::*;
use crate::{NoFootage, RenderOpts, Renderer, render_frame};

const W: u32 = 200;
const H: u32 = 100;

fn setup() -> (Project, ItemId, Comp) {
    setup_sized(W, H)
}

/// [`setup`] with a `w`×`h` comp.
fn setup_sized(w: u32, h: u32) -> (Project, ItemId, Comp) {
    let mut p = Project::default();
    // Exact float maths; 8/16 bpc quantisation has its own tests (tests_color).
    p.settings.bit_depth = effectcraft_project::BitDepth::Bpc32;
    let comp = Comp::new(w, h, FrameRate::FPS_30, Tick::from_seconds_f64(2.0));
    let cid = p.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(comp.clone().into()));
    (p, cid, comp)
}

/// A 3D solid of `w`×`h` centred at `pos`.
fn solid3(p: &mut Project, comp: &Comp, color: [f32; 3], w: u32, h: u32, pos: [f64; 3]) -> Layer {
    let sid = p.add_item("Solid", Label::Red, None, ItemKind::Solid(Solid { color, width: w, height: h, pixel_aspect: 1.0 }));
    let mut l = build::layer(p, comp, "Solid", LayerSource::Solid { item: sid }, (w, h), None);
    l.switches.three_d = true;
    set(&mut l, "transform/position", Value::Vec3(pos));
    l
}

fn set(l: &mut Layer, path: &str, v: Value) {
    l.props.prop_mut(path).unwrap_or_else(|| panic!("no {path}")).value = v;
}

fn push(p: &mut Project, cid: ItemId, l: Layer) {
    // Appended = lowest in the stack.
    p.comp_mut(cid).unwrap().layers.push(l);
}

fn render(p: &Project, cid: ItemId) -> effectcraft_raster::Image {
    render_frame(p, cid, Tick::ZERO, 1.0)
}

fn close(a: f32, b: f32, eps: f32) -> bool {
    (a - b).abs() <= eps
}

fn zoom() -> f64 {
    W as f64 * 50.0 / 36.0
}

// ---------------------------------------------------------------- projection

#[test]
fn z0_plane_matches_2d() {
    let (mut p, cid, comp) = setup();
    let l = solid3(&mut p, &comp, [1.0, 0.0, 0.0], 40, 20, [50.0, 30.0, 0.0]);
    push(&mut p, cid, l);
    let img = render(&p, cid);
    // Covers x 30..70, y 20..40.
    assert_eq!(img.get(31, 21), [1.0, 0.0, 0.0, 1.0]);
    assert_eq!(img.get(68, 38), [1.0, 0.0, 0.0, 1.0]);
    assert_eq!(img.get(29, 30)[3], 0.0);
    assert_eq!(img.get(71, 30)[3], 0.0);
}

#[test]
fn farther_layers_project_smaller() {
    let (mut p, cid, comp) = setup();
    // At z = zoom the plane is twice as far from the eye: half size around the comp centre.
    let l = solid3(&mut p, &comp, [0.0, 1.0, 0.0], 80, 40, [100.0, 50.0, zoom()]);
    push(&mut p, cid, l);
    let img = render(&p, cid);
    // 40×20 centred on (100, 50): x 80..120, y 40..60.
    assert!(img.get(82, 42)[3] > 0.99);
    assert!(img.get(117, 57)[3] > 0.99);
    assert!(img.get(77, 50)[3] < 0.01, "{:?}", img.get(77, 50));
    assert!(img.get(100, 37)[3] < 0.01);
}

#[test]
fn projection_math_matches_camera_state() {
    let cam = default_camera(1920.0, 1080.0);
    let pr = cam.projection(1920.0, 1080.0);
    let p = pr.apply(vec3(100.0, 200.0, 0.0));
    assert!((p.x - 100.0).abs() < 1e-6 && (p.y - 200.0).abs() < 1e-6);
    // A point at depth 2·zoom maps halfway to the centre.
    let q = cam.project(1920.0, 1080.0, vec3(0.0, 0.0, cam.zoom)).unwrap();
    assert!((q.x - 480.0).abs() < 1e-6 && (q.y - 270.0).abs() < 1e-6, "{q:?}");
    assert!(cam.project(1920.0, 1080.0, vec3(960.0, 540.0, -cam.zoom - 10.0)).is_none());
}

#[test]
fn y_rotation_foreshortens_with_correct_perspective() {
    let (mut p, cid, comp) = setup();
    let mut l = solid3(&mut p, &comp, [1.0, 1.0, 1.0], 100, 60, [100.0, 50.0, 0.0]);
    set(&mut l, "transform/rotationY", Value::Scalar(60.0));
    push(&mut p, cid, l);
    let img = render(&p, cid);
    // cos 60° = 0.5: roughly half as wide; the near edge (right, z<0) is taller than the far edge.
    assert!(img.get(100, 50)[3] > 0.99);
    assert!(img.get(140, 50)[3] < 0.01);
    let col_h = |x: u32| (0..H).filter(|&y| img.get(x as i64, y as i64)[3] > 0.5).count();
    assert!(col_h(122) > col_h(78), "near edge {} vs far edge {}", col_h(122), col_h(78));
}

#[test]
fn layer_behind_camera_is_clipped() {
    let (mut p, cid, comp) = setup();
    let l = solid3(&mut p, &comp, [1.0, 0.0, 0.0], 200, 100, [100.0, 50.0, -zoom() - 50.0]);
    push(&mut p, cid, l);
    let img = render(&p, cid);
    assert!(img.data.iter().all(|px| px[3] == 0.0));
}

// ---------------------------------------------------------------- depth ordering

#[test]
fn nearer_layer_wins_regardless_of_stack_order() {
    let (mut p, cid, comp) = setup();
    let far = solid3(&mut p, &comp, [1.0, 0.0, 0.0], 600, 300, [100.0, 50.0, 200.0]);
    let near = solid3(&mut p, &comp, [0.0, 1.0, 0.0], 40, 40, [100.0, 50.0, 0.0]);
    // Far layer is on top of the stack.
    push(&mut p, cid, far);
    push(&mut p, cid, near);
    let img = render(&p, cid);
    assert_eq!(img.get(100, 50), [0.0, 1.0, 0.0, 1.0]);
    assert_eq!(img.get(5, 50)[0], 1.0);
}

#[test]
fn coplanar_layers_keep_stack_order() {
    let (mut p, cid, comp) = setup();
    let top = solid3(&mut p, &comp, [1.0, 0.0, 0.0], 40, 40, [100.0, 50.0, 30.0]);
    let bottom = solid3(&mut p, &comp, [0.0, 0.0, 1.0], 80, 80, [100.0, 50.0, 30.0]);
    push(&mut p, cid, top);
    push(&mut p, cid, bottom);
    let img = render(&p, cid);
    assert_eq!(img.get(100, 50), [1.0, 0.0, 0.0, 1.0]);
}

#[test]
fn intersecting_planes_split_per_pixel() {
    let (mut p, cid, comp) = setup();
    let flat = solid3(&mut p, &comp, [1.0, 0.0, 0.0], 160, 80, [100.0, 50.0, 0.0]);
    let mut tilted = solid3(&mut p, &comp, [0.0, 1.0, 0.0], 160, 80, [100.0, 50.0, 0.0]);
    // Rotated about Y: its right half comes towards the camera, its left half goes behind.
    set(&mut tilted, "transform/rotationY", Value::Scalar(40.0));
    push(&mut p, cid, tilted);
    push(&mut p, cid, flat);
    let img = render(&p, cid);
    assert_eq!(img.get(125, 50), [0.0, 1.0, 0.0, 1.0], "right: tilted plane in front");
    assert_eq!(img.get(75, 50), [1.0, 0.0, 0.0, 1.0], "left: flat plane in front");
}

#[test]
fn two_d_layer_breaks_3d_group() {
    let (mut p, cid, comp) = setup();
    let far_top = solid3(&mut p, &comp, [1.0, 0.0, 0.0], 60, 60, [100.0, 50.0, 300.0]);
    let sid = p.add_item("S2", Label::Red, None, ItemKind::Solid(Solid { color: [0.0, 0.0, 1.0], width: 20, height: 100, pixel_aspect: 1.0 }));
    let mut two_d = build::layer(&mut p, &comp, "2D", LayerSource::Solid { item: sid }, (20, 100), None);
    set(&mut two_d, "transform/position", Value::Vec3([100.0, 50.0, 0.0]));
    let near_bottom = solid3(&mut p, &comp, [0.0, 1.0, 0.0], 200, 100, [100.0, 50.0, 0.0]);
    // Stack: far 3D (top), 2D, near 3D (bottom). The far layer is a separate group above the
    // 2D layer, so it draws over everything even though it is farther away.
    push(&mut p, cid, far_top);
    push(&mut p, cid, two_d);
    push(&mut p, cid, near_bottom);
    let img = render(&p, cid);
    assert_eq!(img.get(100, 50), [1.0, 0.0, 0.0, 1.0]);
    assert_eq!(img.get(5, 5), [0.0, 1.0, 0.0, 1.0]);
}

// ---------------------------------------------------------------- lighting

fn light(p: &mut Project, comp: &Comp, kind: LightKind, pos: [f64; 3]) -> Layer {
    let mut l = build::layer(p, comp, "Light", LayerSource::Light { kind }, (W, H), None);
    if kind != LightKind::Ambient {
        set(&mut l, "transform/position", Value::Vec3(pos));
    }
    l
}

fn no_specular(l: &mut Layer) {
    set(l, "materialOptions/specularIntensity", Value::Scalar(0.0));
}

#[test]
fn head_on_point_light_scales_by_diffuse() {
    let (mut p, cid, comp) = setup();
    let mut s = solid3(&mut p, &comp, [1.0, 0.8, 0.6], 200, 100, [100.0, 50.0, 0.0]);
    no_specular(&mut s);
    let l = light(&mut p, &comp, LightKind::Point, [100.0, 50.0, -500.0]);
    push(&mut p, cid, l);
    push(&mut p, cid, s);
    let img = render(&p, cid);
    let c = img.get(100, 50);
    // Diffuse 50% · N·L = 1 · intensity 100%.
    assert!(close(c[0], 0.5, 1e-3) && close(c[1], 0.4, 1e-3) && close(c[2], 0.3, 1e-3), "{c:?}");
    // Off-axis pixels are lit at a grazing angle → darker.
    assert!(img.get(2, 2)[0] < c[0]);
}

#[test]
fn ambient_light_uses_ambient_coefficient() {
    let (mut p, cid, comp) = setup();
    let mut s = solid3(&mut p, &comp, [0.8, 0.8, 0.8], 200, 100, [100.0, 50.0, 0.0]);
    set(&mut s, "materialOptions/ambient", Value::Scalar(50.0));
    let mut l = light(&mut p, &comp, LightKind::Ambient, [0.0; 3]);
    set(&mut l, "lightOptions/intensity", Value::Scalar(50.0));
    push(&mut p, cid, l);
    push(&mut p, cid, s);
    let c = render(&p, cid).get(10, 10);
    assert!(close(c[0], 0.8 * 0.5 * 0.5, 1e-4), "{c:?}");
}

#[test]
fn lights_off_or_not_accepting_lights_render_unlit() {
    let (mut p, cid, comp) = setup();
    let mut s = solid3(&mut p, &comp, [0.3, 0.6, 0.9], 200, 100, [100.0, 50.0, 0.0]);
    set(&mut s, "materialOptions/acceptsLights", Value::Bool(false));
    let l = light(&mut p, &comp, LightKind::Point, [100.0, 50.0, -500.0]);
    push(&mut p, cid, l);
    push(&mut p, cid, s);
    let c = render(&p, cid).get(100, 50);
    assert!(close(c[0], 0.3, 1e-5) && close(c[2], 0.9, 1e-5), "{c:?}");
}

#[test]
fn light_behind_layer_needs_transmission() {
    let (mut p, cid, comp) = setup();
    let mut s = solid3(&mut p, &comp, [1.0, 1.0, 1.0], 200, 100, [100.0, 50.0, 0.0]);
    no_specular(&mut s);
    let l = light(&mut p, &comp, LightKind::Point, [100.0, 50.0, 500.0]);
    push(&mut p, cid, l);
    push(&mut p, cid, s.clone());
    assert!(render(&p, cid).get(100, 50)[0] < 1e-4);
    // 100% transmission passes the light through the layer.
    let c = p.comp_mut(cid).unwrap();
    set(&mut c.layers[1], "materialOptions/lightTransmission", Value::Scalar(100.0));
    let v = render(&p, cid).get(100, 50)[0];
    assert!(close(v, 0.5, 1e-3), "{v}");
}

#[test]
fn specular_highlight_adds_light() {
    let (mut p, cid, comp) = setup();
    let s = solid3(&mut p, &comp, [0.5, 0.5, 0.5], 200, 100, [100.0, 50.0, 0.0]);
    let l = light(&mut p, &comp, LightKind::Point, [100.0, 50.0, -zoom()]);
    push(&mut p, cid, l);
    push(&mut p, cid, s);
    let c = render(&p, cid).get(100, 50);
    // 0.5·0.5 diffuse + 0.5 specular (N·H = 1) tinted by the layer colour (Metal 100%) = 0.5.
    assert!(close(c[0], 0.25 + 0.25, 2e-3), "{c:?}");
}

#[test]
fn spot_cone_limits_light() {
    let (mut p, cid, comp) = setup();
    let mut s = solid3(&mut p, &comp, [1.0, 1.0, 1.0], 200, 100, [100.0, 50.0, 0.0]);
    no_specular(&mut s);
    let mut l = light(&mut p, &comp, LightKind::Spot, [100.0, 50.0, -200.0]);
    set(&mut l, "transform/poi", Value::Vec3([100.0, 50.0, 0.0]));
    set(&mut l, "lightOptions/coneAngle", Value::Scalar(20.0));
    set(&mut l, "lightOptions/coneFeather", Value::Scalar(0.0));
    push(&mut p, cid, l);
    push(&mut p, cid, s);
    let img = render(&p, cid);
    assert!(img.get(100, 50)[0] > 0.45);
    // tan(10°)·200 ≈ 35 px radius.
    assert!(img.get(160, 50)[0] < 1e-4);
}

#[test]
fn falloff_inverse_square_clamped() {
    let mut ls = LightState::from_layer(&crate::EvalCtx::new(&Project::default(), ItemId(0), &Comp::new(W, H, FrameRate::FPS_30, Tick::ZERO), Tick::ZERO), &{
        let (mut p, _, comp) = setup();
        light(&mut p, &comp, LightKind::Point, [0.0, 0.0, 0.0])
    })
    .unwrap();
    ls.falloff = 2;
    ls.radius = 100.0;
    assert!((ls.attenuation(vec3(50.0, 0.0, 0.0)) - 1.0).abs() < 1e-12);
    assert!((ls.attenuation(vec3(200.0, 0.0, 0.0)) - 0.25).abs() < 1e-12);
    ls.falloff = 1;
    ls.falloff_distance = 100.0;
    assert!((ls.attenuation(vec3(150.0, 0.0, 0.0)) - 0.5).abs() < 1e-12);
    assert_eq!(ls.attenuation(vec3(250.0, 0.0, 0.0)), 0.0);
}

// ---------------------------------------------------------------- shadows

#[test]
fn caster_shadows_receiver() {
    let (mut p, cid, comp) = setup();
    let mut recv = solid3(&mut p, &comp, [1.0, 1.0, 1.0], 200, 100, [100.0, 50.0, 100.0]);
    no_specular(&mut recv);
    let mut caster = solid3(&mut p, &comp, [1.0, 1.0, 1.0], 20, 20, [60.0, 50.0, 0.0]);
    no_specular(&mut caster);
    set(&mut caster, "materialOptions/castsShadows", Value::Enum(1));
    // Parallel light straight along +z: the shadow lands right behind the caster.
    let mut l = light(&mut p, &comp, LightKind::Parallel, [100.0, 50.0, -500.0]);
    set(&mut l, "transform/poi", Value::Vec3([100.0, 50.0, 0.0]));
    set(&mut l, "lightOptions/castsShadows", Value::Bool(true));
    push(&mut p, cid, l);
    push(&mut p, cid, caster);
    push(&mut p, cid, recv);
    let img = render(&p, cid);
    // Lit receiver away from the shadow: 0.5.
    assert!(close(img.get(150, 50)[0], 0.5, 1e-3));
    // Light from the left (direction (300, 0, 500)): the shadow shifts +60 px at the receiver's
    // depth, to world x 110..130 → screen ≈ 107..122.
    let c = p.comp_mut(cid).unwrap();
    set(&mut c.layers[0], "transform/position", Value::Vec3([100.0 - 300.0, 50.0, -500.0]));
    let img = render(&p, cid);
    let lit = img.get(150, 50)[0];
    let expect = 0.5 * (500.0 / (300.0f64 * 300.0 + 500.0 * 500.0).sqrt()) as f32;
    assert!(close(lit, expect, 1e-3), "lit {lit} vs {expect}");
    assert!(img.get(115, 50)[0] < 1e-3, "shadowed {:?}", img.get(115, 50));
    assert!(close(img.get(60, 50)[0], expect, 1e-3), "caster itself is lit");
}

#[test]
fn shadow_darkness_and_accepts_off() {
    let (mut p, cid, comp) = setup();
    let mut recv = solid3(&mut p, &comp, [1.0, 1.0, 1.0], 400, 200, [100.0, 50.0, 100.0]);
    no_specular(&mut recv);
    let mut caster = solid3(&mut p, &comp, [1.0, 1.0, 1.0], 400, 200, [100.0, 50.0, 0.0]);
    set(&mut caster, "materialOptions/castsShadows", Value::Enum(2)); // Only: invisible caster
    let mut l = light(&mut p, &comp, LightKind::Parallel, [100.0, 50.0, -500.0]);
    set(&mut l, "transform/poi", Value::Vec3([100.0, 50.0, 0.0]));
    set(&mut l, "lightOptions/castsShadows", Value::Bool(true));
    set(&mut l, "lightOptions/shadowDarkness", Value::Scalar(50.0));
    push(&mut p, cid, l);
    push(&mut p, cid, caster);
    push(&mut p, cid, recv);
    let v = render(&p, cid).get(100, 50)[0];
    assert!(close(v, 0.25, 1e-3), "half-dark shadow: {v}");
    let c = p.comp_mut(cid).unwrap();
    set(&mut c.layers[2], "materialOptions/acceptsShadows", Value::Enum(0));
    let v = render(&p, cid).get(100, 50)[0];
    assert!(close(v, 0.5, 1e-3), "no shadow accepted: {v}");
}

#[test]
fn shadow_diffusion_is_a_soft_ramp_not_copies() {
    // #2444: a wide Shadow Diffusion stamped 3 × 3 copies of the caster, so the penumbra stepped
    // through three flat levels instead of ramping smoothly from lit to shadowed.
    let (mut p, cid, comp) = setup();
    let mut recv = solid3(&mut p, &comp, [1.0, 1.0, 1.0], 400, 200, [100.0, 50.0, 100.0]);
    no_specular(&mut recv);
    let mut caster = solid3(&mut p, &comp, [1.0, 1.0, 1.0], 100, 200, [40.0, 50.0, 0.0]);
    set(&mut caster, "materialOptions/castsShadows", Value::Enum(2)); // Only: invisible caster
    let mut l = light(&mut p, &comp, LightKind::Parallel, [100.0, 50.0, -500.0]);
    set(&mut l, "transform/poi", Value::Vec3([100.0, 50.0, 0.0]));
    set(&mut l, "lightOptions/castsShadows", Value::Bool(true));
    // 100 px to the caster over the parallel light's 1000: a 15 px penumbra radius.
    set(&mut l, "lightOptions/shadowDiffusion", Value::Scalar(150.0));
    push(&mut p, cid, l);
    push(&mut p, cid, caster);
    push(&mut p, cid, recv);
    let img = render(&p, cid);
    let row: Vec<f32> = (0..i64::from(W)).map(|x| img.get(x, 50)[0]).collect();
    // The row crosses both vertical edges of the caster's shadow: lit, ramp, shadowed, ramp, lit.
    assert!(row.iter().any(|v| *v < 0.01) && close(row[W as usize - 1], 0.5, 1e-3), "shadow and light: {row:?}");
    let ramp = row.iter().filter(|v| **v > 0.02 && **v < 0.48).count();
    assert!(ramp >= 16, "two penumbras several pixels wide: {row:?}");
    let step = row.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0f32, f32::max);
    assert!(step < 0.08, "no jumps between copies of the caster (largest step {step}): {row:?}");
}

// ---------------------------------------------------------------- cameras

fn camera(p: &mut Project, comp: &Comp) -> Layer {
    build::layer(p, comp, "Camera", LayerSource::Camera, (comp.width, comp.height), None)
}

#[test]
fn default_camera_layer_matches_comp_camera() {
    let (mut p, cid, comp) = setup();
    let cam = camera(&mut p, &comp);
    assert_eq!(cam.props.prop("cameraOptions/zoom").unwrap().value.as_f64(), zoom());
    let s = solid3(&mut p, &comp, [1.0, 0.0, 0.0], 40, 20, [50.0, 30.0, 0.0]);
    push(&mut p, cid, s.clone());
    let a = render(&p, cid);
    p.comp_mut(cid).unwrap().layers.insert(0, cam);
    let b = render(&p, cid);
    assert_eq!(a, b);
}

#[test]
fn two_node_camera_looks_at_poi() {
    let (mut p, cid, comp) = setup();
    let mut cam = camera(&mut p, &comp);
    // Look at a layer far to the right: it lands in the middle of the frame.
    set(&mut cam, "transform/poi", Value::Vec3([600.0, 50.0, 0.0]));
    set(&mut cam, "transform/position", Value::Vec3([600.0, 50.0, -zoom()]));
    let s = solid3(&mut p, &comp, [0.0, 0.0, 1.0], 20, 20, [600.0, 50.0, 0.0]);
    push(&mut p, cid, cam);
    push(&mut p, cid, s);
    let img = render(&p, cid);
    assert!(img.get(100, 50)[2] > 0.99);
    assert!(img.get(80, 50)[3] < 0.01);
}

#[test]
fn one_node_camera_uses_orientation() {
    let (mut p, cid, comp) = setup();
    let mut cam = camera(&mut p, &comp);
    cam.auto_orient = effectcraft_project::AutoOrient::Off;
    set(&mut cam, "transform/position", Value::Vec3([100.0, 50.0, 0.0]));
    // Turn to look along +x.
    set(&mut cam, "transform/orientation", Value::Vec3(orientation_for(vec3(1.0, 0.0, 0.0))));
    let mut s = solid3(&mut p, &comp, [1.0, 1.0, 0.0], 40, 40, [400.0, 50.0, 0.0]);
    set(&mut s, "transform/rotationY", Value::Scalar(90.0));
    push(&mut p, cid, cam);
    push(&mut p, cid, s);
    let img = render(&p, cid);
    assert!(img.get(100, 50)[3] > 0.99, "{:?}", img.get(100, 50));
}

#[test]
fn orientation_for_round_trips() {
    for d in [vec3(1.0, 0.0, 0.0), vec3(0.0, 0.0, 1.0), vec3(-0.3, 0.4, 0.8), vec3(0.2, -0.9, -0.1)] {
        let o = orientation_for(d);
        let f = effectcraft_geom::Mat4::orientation(Vec3::from(o)).apply_vec(vec3(0.0, 0.0, 1.0));
        assert!((f - d.normalize()).length() < 1e-9, "{d:?} → {o:?} → {f:?}");
    }
}

/// A comp whose camera (layer 0) has depth of field, Aperture 60 and Focus Distance `focus`, over
/// a white `w`×`h` 3D solid (layer 1) centred in the frame at z = 0, scaled `scale` %.
fn dof_scene(focus: f64, (w, h): (u32, u32), scale: f64) -> (Project, ItemId) {
    let (mut p, cid, comp) = setup();
    let mut cam = camera(&mut p, &comp);
    set(&mut cam, "cameraOptions/dof", Value::Bool(true));
    set(&mut cam, "cameraOptions/aperture", Value::Scalar(60.0));
    set(&mut cam, "cameraOptions/focusDistance", Value::Scalar(focus));
    let mut s = solid3(&mut p, &comp, [1.0, 1.0, 1.0], w, h, [100.0, 50.0, 0.0]);
    set(&mut s, "transform/scale", Value::Vec3([scale, scale, 100.0]));
    push(&mut p, cid, cam);
    push(&mut p, cid, s);
    (p, cid)
}

/// The blur radius map of a [`dof_scene`]'s `w`×`h` plane as its camera sees it, and the cap it
/// is held to.
fn plane_dof_radii(p: &Project, cid: ItemId, (w, h): (u32, u32)) -> (Vec<f32>, f64) {
    let cp = p.comp(cid).unwrap();
    let ctx = crate::EvalCtx::new(p, cid, cp, Tick::ZERO);
    let cs = super::camera::layer_camera(&ctx, &cp.layers[0]);
    let dof = cs.dof.unwrap();
    let cap = super::compose::dof_radius_cap(&dof, w, h);
    (super::compose::dof_radii_at(&cs, &dof, ctx.world_matrix(&cp.layers[1]), (w as usize, h as usize), [0.0; 2], 1.0, cap), cap)
}

#[test]
fn depth_of_field_blurs_out_of_focus_layers() {
    // In focus (focus distance = zoom = distance to z=0): hard edge at x = 70.
    let (mut p, cid) = dof_scene(zoom(), (60, 60), 100.0);
    let a = render(&p, cid);
    assert!(a.get(71, 50)[3] > 0.99 && a.get(69, 50)[3] < 0.01);
    let c = p.comp_mut(cid).unwrap();
    set(&mut c.layers[0], "cameraOptions/focusDistance", Value::Scalar(zoom() * 0.5));
    let b = render(&p, cid);
    let e = b.get(70, 50)[3];
    assert!(e > 0.1 && e < 0.9, "soft edge {e}");
    assert!(b.get(66, 50)[3] > 0.01);
}

/// A non-finite Focus Distance doesn't reach the blur: the camera focuses on the property's
/// default plane (`zoom`) instead.
#[test]
fn dof_falls_back_when_focus_distance_is_not_finite() {
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let (p, cid) = dof_scene(bad, (60, 60), 100.0);
        let cp = p.comp(cid).unwrap();
        let ctx = crate::EvalCtx::new(&p, cid, cp, Tick::ZERO);
        let cs = crate::three_d::camera::layer_camera(&ctx, &cp.layers[0]);
        let f = cs.dof.unwrap().focus;
        assert!((f - zoom()).abs() < 1e-9, "{bad}: evaluated to {f}, expected the fallback to zoom {}", zoom());
        // The z = 0 plane is in focus: hard edge, finite pixels.
        let img = render(&p, cid);
        assert!(img.get(71, 50)[3] > 0.99 && img.get(69, 50)[3] < 0.01, "{bad}: the edge should be hard");
        assert!(img.data.iter().all(|px| px.iter().all(|c| c.is_finite())), "{bad}: non-finite pixels");
    }
}

/// The Classic 3D blur stays bounded for degenerate inputs: a 0%-scaled 3D layer off the focal
/// plane (e.g. the first frame of a scale-in) or a huge but finite Focus Distance asks for a
/// radius of billions of buffer pixels, whose padded buffer can't be allocated.
#[test]
fn dof_blur_radius_is_bounded_for_degenerate_inputs() {
    let scene = |focus: f64, scale: f64| {
        let (p, cid) = dof_scene(focus, (60, 60), scale);
        render(&p, cid)
    };
    let finite = |img: &effectcraft_raster::Image| img.data.iter().all(|px| px.iter().all(|c| c.is_finite()));
    // A 0%-scaled layer 10 px off the focal plane: an ordinary defocus times 1/sx (sx = 1e-9).
    assert!(finite(&scene(zoom() + 10.0, 0.0)), "zero-scaled: non-finite pixels");
    // Huge but finite Focus Distances (typed in, or a large expression result): the blur is as
    // large as the buffer budget allows, never refused (which would render the layer sharp).
    // 1e307 overflows the circle of confusion itself to infinity: still the largest blur.
    let focus = 1.0e307;
    let img = scene(focus, 100.0);
    assert!(finite(&img), "focus {focus:e}: non-finite pixels");
    assert!(img.get(100, 50)[3] < 0.5, "focus {focus:e}: the layer should be spread out, not sharp ({})", img.get(100, 50)[3]);
}

/// The blur radius map of a plane: a 0%-scaled plane is degenerate on screen and isn't blurred;
/// any other radius stays within the buffer budget's cap.
#[test]
fn dof_radii_skip_degenerate_planes_and_respect_the_cap() {
    let radii = |focus: f64, scale: f64| {
        let (p, cid) = dof_scene(focus, (60, 60), scale);
        plane_dof_radii(&p, cid, (60, 60))
    };
    let (r, _) = radii(zoom() + 10.0, 0.0);
    assert!(r.iter().all(|&r| r == 0.0), "a 0%-scaled plane is not blurred");
    let (r, cap) = radii(1.0e12, 100.0);
    assert!(cap > 1000.0, "a 60×60 buffer may blur by well over 1000 px: {cap}");
    assert!(r.iter().all(|&r| r as f64 <= cap && r as f64 > cap - 1.0), "huge focus: every radius at the cap {cap}");
}

/// A NaN blur radius has no defocus, so the plane isn't blurred, where `min` would make NaN the
/// cap, the largest blur there is. Values from an expression or a script can produce one in two
/// ways: a plane and a camera at finite but opposite extreme depths (z = ±1e308), whose depth
/// overflows to infinity, so its slope across the buffer is ∞ − ∞ and every pixel's depth is NaN;
/// and Aperture 1e308 at Blur Level 0 %, whose circle of confusion overflows to infinity before
/// the blur level scales it to ∞ × 0, at a finite depth that a check on the depth alone would let
/// through.
#[test]
fn dof_radii_are_zero_where_the_radius_is_nan() {
    let radii = |edit: &dyn Fn(&mut effectcraft_project::Layers)| {
        let (mut p, cid) = dof_scene(zoom() + 10.0, (60, 60), 100.0);
        edit(&mut p.comp_mut(cid).unwrap().layers);
        plane_dof_radii(&p, cid, (60, 60))
    };
    let nan_depth = radii(&|l| {
        set(&mut l[0], "transform/position", Value::Vec3([100.0, 50.0, -1.0e308]));
        set(&mut l[1], "transform/position", Value::Vec3([100.0, 50.0, 1.0e308]));
    });
    let nan_coc = radii(&|l| {
        set(&mut l[0], "cameraOptions/aperture", Value::Scalar(1.0e308));
        set(&mut l[0], "cameraOptions/blurLevel", Value::Scalar(0.0));
    });
    for (case, (r, cap)) in [("NaN depth", nan_depth), ("∞ × 0 circle of confusion", nan_coc)] {
        assert!(r.iter().all(|&r| r == 0.0), "{case}: not blurred (cap {cap}): {:?}", &r[..4]);
    }
}

/// A plane as long as a layer may be ([`effectcraft_project::limits::MAX_SIZE`]) can't be
/// padded for its blur: the padded copy is well within the area budget, but longer on a side
/// than a layer may be. It is drawn sharp instead, whichever side is the long one. Half as long,
/// the same defocused plane blurs.
#[test]
fn dof_blur_refuses_a_padded_buffer_longer_than_a_layer() {
    // A 20 px strip `len` px long through the centre of the frame, lying across it or up it, with
    // a ~15 px blur radius: its soft and opaque pixels on the frame's centre line at right angles
    // to it.
    let strip = |len: u32, across: bool| {
        let (p, cid) = dof_scene(zoom() * 0.5, if across { (len, 20) } else { (20, len) }, 100.0);
        let img = render(&p, cid);
        let line: Vec<(i64, i64)> = if across { (0..H as i64).map(|y| (100, y)).collect() } else { (0..W as i64).map(|x| (x, 50)).collect() };
        (soft_count(&img, line.iter().copied()), line.iter().filter(|&&(x, y)| img.get(x, y)[3] > 0.99).count())
    };
    let max = effectcraft_project::limits::MAX_SIZE;
    for across in [true, false] {
        let (soft, _) = strip(max / 2, across);
        assert!(soft > 10, "a {}-px-long plane out of focus blurs (across {across}): {soft} soft px", max / 2);
        let (soft, opaque) = strip(max, across);
        assert!(
            soft == 0 && opaque == 20,
            "a {max}-px-long plane is drawn sharp, not padded past the largest layer size (across {across}): {soft} soft px, {opaque} opaque"
        );
    }
}

/// Two layers that look the same on screen (400×100 at 100%, 1600×400 at 25%) at the same depth
/// blur by the same amount on screen: the radius bound must not depend on the layer's scale.
#[test]
fn dof_blur_is_independent_of_layer_scale() {
    let ramp = |w: u32, h: u32, scale: f64| {
        let (mut p, cid, comp) = setup_sized(800, 400);
        let zoom = 800.0 * 50.0 / 36.0;
        let mut cam = camera(&mut p, &comp);
        set(&mut cam, "cameraOptions/dof", Value::Bool(true));
        set(&mut cam, "cameraOptions/aperture", Value::Scalar(200.0));
        // coc = aperture·|z − f| / z: a 40 px comp radius on the z = 0 plane (depth = zoom).
        set(&mut cam, "cameraOptions/focusDistance", Value::Scalar(zoom + 2.0 * 40.0 * zoom / 200.0));
        let mut s = solid3(&mut p, &comp, [1.0, 1.0, 1.0], w, h, [400.0, 200.0, 0.0]);
        set(&mut s, "transform/scale", Value::Vec3([scale, scale, 100.0]));
        push(&mut p, cid, cam);
        push(&mut p, cid, s);
        let img = render(&p, cid);
        soft_count(&img, (0..400).map(|x| (x, 200)))
    };
    let (full, quarter) = (ramp(400, 100, 100.0), ramp(1600, 400, 25.0));
    assert!(full > 60, "the out-of-focus edge should be soft: {full}");
    assert!(full.abs_diff(quarter) <= 2, "same on-screen layer, same depth: {full} px at 100% vs {quarter} px at 25%");
}

/// The same frame at Full and Half resolution shows the same blur (in comp pixels). The radius
/// (~100 px) is large so that any bound that depends on the resolution would show.
#[test]
fn dof_blur_matches_across_render_resolutions() {
    let (mut p, cid, comp) = setup_sized(800, 400);
    let zoom = 800.0 * 50.0 / 36.0;
    let mut cam = camera(&mut p, &comp);
    set(&mut cam, "cameraOptions/dof", Value::Bool(true));
    set(&mut cam, "cameraOptions/aperture", Value::Scalar(200.0));
    set(&mut cam, "cameraOptions/focusDistance", Value::Scalar(2.0 * zoom));
    let s = solid3(&mut p, &comp, [1.0, 1.0, 1.0], 400, 100, [400.0, 200.0, 0.0]);
    push(&mut p, cid, cam);
    push(&mut p, cid, s);
    let ramp = |scale: f64| {
        let img = render_frame(&p, cid, Tick::ZERO, scale);
        let (w, h) = (img.width as i64, img.height as i64);
        soft_count(&img, (0..w / 2).map(|x| (x, h / 2))) as f64 / scale
    };
    let (full, half) = (ramp(1.0), ramp(0.5));
    assert!(full > 150.0, "a ~100 px radius must not be clamped: {full} comp px");
    assert!((full - half).abs() <= 4.0, "Full {full} vs Half {half} comp px");
}

/// `Dof::coc` treats a non-finite focus or depth as in focus.
#[test]
fn dof_coc_is_zero_for_non_finite_inputs() {
    let d = |focus: f64| super::camera::Dof { focus, aperture: 50.0, blur_level: 1.0, iris: Default::default(), highlight: Default::default() };
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(d(bad).coc(500.0), 0.0, "focus {bad}");
        assert_eq!(d(400.0).coc(bad), 0.0, "depth {bad}");
    }
    assert!(d(400.0).coc(500.0) > 0.0);
}

/// Pixels among `pts` whose alpha is strictly between 0.05 and 0.95.
fn soft_count(img: &effectcraft_raster::Image, pts: impl Iterator<Item = (i64, i64)>) -> usize {
    pts.filter(|&(x, y)| (0.05..0.95).contains(&img.get(x, y)[3])).count()
}

/// Pixels in column `x` whose alpha is strictly between 0.05 and 0.95.
fn soft_px(img: &effectcraft_raster::Image, x: i64) -> usize {
    soft_count(img, (0..img.height as i64).map(|y| (x, y)))
}

#[test]
fn tilted_layer_blurs_progressively_with_depth() {
    let (mut p, cid, comp) = setup();
    let mut cam = camera(&mut p, &comp);
    set(&mut cam, "cameraOptions/dof", Value::Bool(true));
    set(&mut cam, "cameraOptions/aperture", Value::Scalar(80.0));
    set(&mut cam, "cameraOptions/irisShape", Value::Enum(4)); // Hexagon
    let mut s = solid3(&mut p, &comp, [1.0, 1.0, 1.0], 160, 40, [100.0, 50.0, 0.0]);
    set(&mut s, "transform/rotationY", Value::Scalar(60.0));
    push(&mut p, cid, cam);
    push(&mut p, cid, s);
    let img = render(&p, cid);
    // The centre column sits on the focal plane: a hard top edge. The ends are 70 px in front of
    // and behind it: soft.
    let xs: Vec<i64> = (0..W as i64).filter(|&x| img.get(x, 50)[3] > 0.5).collect();
    let (x0, x1) = (xs[0], *xs.last().unwrap());
    let at = |f: f64| x0 + ((x1 - x0) as f64 * f) as i64;
    let (centre, left, right) = (soft_px(&img, 100), soft_px(&img, at(0.1)), soft_px(&img, at(0.9)));
    assert!(centre <= 2, "centre {centre}");
    assert!(left >= 4 && right >= 4, "ends {left} {right}");
}

#[test]
fn fast_rectangle_bokeh_is_a_square_box_and_highlight_gain_brightens_it() {
    // A small bright square far out of focus: its blur takes the iris' shape.
    let spot = |shape: u32, gain: f64| {
        let (mut p, cid, comp) = setup();
        let mut cam = camera(&mut p, &comp);
        set(&mut cam, "cameraOptions/dof", Value::Bool(true));
        set(&mut cam, "cameraOptions/aperture", Value::Scalar(120.0));
        set(&mut cam, "cameraOptions/focusDistance", Value::Scalar(zoom() * 0.5));
        set(&mut cam, "cameraOptions/irisShape", Value::Enum(shape));
        set(&mut cam, "cameraOptions/highlightGain", Value::Scalar(gain));
        set(&mut cam, "cameraOptions/highlightThreshold", Value::Scalar(200.0));
        let s = solid3(&mut p, &comp, [1.0, 1.0, 1.0], 2, 2, [100.0, 50.0, 0.0]);
        push(&mut p, cid, cam);
        push(&mut p, cid, s);
        render(&p, cid)
    };
    let (dec, rect) = (spot(8, 0.0), spot(0, 0.0));
    // Fast Rectangle: a box.
    let (x0, x1) = (0..W as i64).filter(|&x| rect.get(x, 50)[3] > 1e-4).fold((i64::MAX, 0), |(a, b), x| (a.min(x), b.max(x)));
    let y_extent = (0..H as i64).filter(|&y| rect.get(100, y)[3] > 1e-4).count() as i64;
    assert!(((x1 - x0 + 1) - y_extent).abs() <= 2, "square box {} vs {}", x1 - x0 + 1, y_extent);
    // Highlight Gain brightens the blurred highlight.
    let lit = spot(8, 100.0);
    let sum = |img: &effectcraft_raster::Image| img.data.iter().map(|q| q[0]).sum::<f32>();
    assert!(sum(&lit) > sum(&dec) * 1.5, "{} vs {}", sum(&lit), sum(&dec));
}

// ---------------------------------------------------------------- views

#[test]
fn view_ids_round_trip() {
    for v in View3D::ALL {
        assert_eq!(View3D::from_id(v.id()), Some(v));
        assert_eq!(View3D::from_id(v.label()), Some(v));
    }
}

#[test]
fn front_view_is_orthographic() {
    let (mut p, cid, comp) = setup();
    // In an orthographic view depth doesn't change size.
    let a = solid3(&mut p, &comp, [1.0, 0.0, 0.0], 40, 40, [60.0, 50.0, 0.0]);
    let b = solid3(&mut p, &comp, [0.0, 1.0, 0.0], 40, 40, [140.0, 50.0, 1000.0]);
    push(&mut p, cid, a);
    push(&mut p, cid, b);
    let mut vc = default_view_cam(View3D::Front, W as f64, H as f64);
    vc.zoom = 1.0;
    let opts = RenderOpts { view: Some(vc.state()), ..Default::default() };
    let img = Renderer::new(&p, &NoFootage, opts).comp_frame(cid, Tick::ZERO);
    assert!(img.get(41, 50)[0] > 0.99 && img.get(39, 50)[3] < 0.01);
    assert!(img.get(121, 50)[1] > 0.99 && img.get(159, 50)[1] > 0.99 && img.get(161, 50)[3] < 0.01);
}

#[test]
fn top_view_sees_planes_edge_on() {
    let (mut p, cid, comp) = setup();
    let a = solid3(&mut p, &comp, [1.0, 0.0, 0.0], 100, 100, [100.0, 50.0, 0.0]);
    let mut b = solid3(&mut p, &comp, [0.0, 1.0, 0.0], 100, 100, [100.0, 50.0, 0.0]);
    set(&mut b, "transform/rotationX", Value::Scalar(90.0));
    push(&mut p, cid, a);
    push(&mut p, cid, b);
    let mut vc = default_view_cam(View3D::Top, W as f64, H as f64);
    vc.zoom = 1.0;
    let opts = RenderOpts { view: Some(vc.state()), ..Default::default() };
    let img = Renderer::new(&p, &NoFootage, opts).comp_frame(cid, Tick::ZERO);
    // From the top, the X-rotated plane is a 100×100 square; the upright one is a line.
    assert!(img.get(100, 30)[1] > 0.99 && img.get(100, 70)[1] > 0.99);
    assert!(img.get(100, 30)[0] < 0.01);
}

#[test]
fn rig_orbit_keeps_distance_and_pan_moves_both() {
    let vc = default_view_cam(View3D::Custom1, 1920.0, 1080.0);
    let mut r = Rig::from_view(&vc);
    let d0 = (r.eye - r.poi).length();
    r.orbit(37.0, -15.0);
    assert!(((r.eye - r.poi).length() - d0).abs() < 1e-6);
    let (e, p) = (r.eye, r.poi);
    r.pan(10.0, 0.0);
    assert!(((r.eye - e) - (r.poi - p)).length() < 1e-9);
    r.dolly(100.0, false);
    assert!(((r.eye - r.poi).length() - (d0 - 100.0)).abs() < 1e-6);
    // Pitch is clamped short of the poles.
    r.orbit(0.0, 500.0);
    let off = r.eye - r.poi;
    assert!(off.y.abs() / off.length() < 0.9999);
}

/// Counts the expressions run on camera layers; moves the camera 10 px a second.
struct CameraCounting(std::sync::atomic::AtomicUsize);
impl crate::ExprHost for CameraCounting {
    fn eval(&self, ctx: &EvalCtx, layer: &Layer, prop: &effectcraft_project::Property, value: &Value) -> Result<Value, String> {
        if layer.is_camera() {
            self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if prop.match_id == "position" {
                let mut v = value.as_vec3();
                v[0] += 10.0 * ctx.time.seconds();
                return Ok(Value::Vec3(v));
            }
        }
        Ok(value.clone())
    }
}

/// A comp with an expression-driven camera and `n` 3D solids.
fn moving_camera_comp(n: usize) -> (Project, ItemId, Vec<Layer>) {
    let (mut p, cid, comp) = setup();
    let mut cam = camera(&mut p, &comp);
    cam.props.prop_mut("transform/position").unwrap().expr = Some(effectcraft_project::Expression { text: "moves".into(), enabled: true });
    let layers: Vec<Layer> = (0..n).map(|i| solid3(&mut p, &comp, [1.0, 0.0, 0.0], 40, 20, [20.0 * i as f64, 30.0, 0.0])).collect();
    let c = p.comp_mut(cid).unwrap();
    c.layers.push(cam);
    c.layers.extend(layers.iter().cloned());
    (p, cid, layers)
}

/// Viewer lag on a project whose camera is driven by expressions: every 3D layer's
/// `layer_to_comp` asked for the active camera again and re-ran the camera's expressions, so
/// a frame of N 3D layers ran them N times. Inside an `EvalMemo` scope they run once per time.
#[test]
fn a_memo_runs_the_cameras_expressions_once_per_frame() {
    let (p, cid, layers) = moving_camera_comp(5);
    let host = CameraCounting(std::sync::atomic::AtomicUsize::new(0));
    let count = || host.0.swap(0, std::sync::atomic::Ordering::Relaxed);
    let c = p.comp(cid).unwrap();
    let at = |s: f64| EvalCtx { expr: Some(&host), ..EvalCtx::new(&p, cid, c, Tick::from_seconds_f64(s)) };
    let frame = |ctx: &EvalCtx| layers.iter().map(|l| ctx.layer_to_comp(l)).collect::<Vec<_>>();

    // Control: without a scope every layer re-runs the camera's expressions.
    let plain = frame(&at(0.5));
    let per_layer = count();
    assert!(per_layer >= layers.len(), "the fixture must run the camera's expression for each layer ({per_layer})");

    let memo = EvalMemo::scope(&p);
    let first = frame(&at(0.5));
    let once = count();
    assert!(once > 0 && once * layers.len() <= per_layer, "{once} runs inside the scope, {per_layer} without");
    assert_eq!(first, plain, "a remembered camera places the layers exactly where a fresh one does");
    frame(&at(0.5));
    assert_eq!(count(), 0, "the same frame again runs no expression");
    // Another time is another camera: the expression moved it.
    let later = frame(&at(1.5));
    assert!(count() > 0, "a new time works the camera out again");
    assert_ne!(later, first, "the camera at 1.5 s is not the one at 0.5 s");
    drop(memo);

    frame(&at(0.5));
    assert!(count() >= layers.len(), "after the scope ends nothing is remembered");
}

/// A memo scope for one project never answers for another project at the same time, such as the
/// live project beside the snapshot the viewer draws.
#[test]
fn a_memo_ignores_other_projects() {
    let (mut p, cid, comp) = setup();
    let cam = camera(&mut p, &comp);
    p.comp_mut(cid).unwrap().layers.push(cam);
    let mut q = p.clone();
    q.comp_mut(cid).unwrap().layers[0].props.prop_mut("transform/position").unwrap().value = Value::Vec3([0.0, 0.0, -500.0]);
    let _memo = EvalMemo::scope(&p);
    let (pc, qc) = (p.comp(cid).unwrap(), q.comp(cid).unwrap());
    let a = active_camera(&EvalCtx::new(&p, cid, pc, Tick::ZERO));
    let b = active_camera(&EvalCtx::new(&q, cid, qc, Tick::ZERO));
    assert_ne!(a.eye, b.eye, "the other project's camera is its own");
}

/// A frame drawn on the CPU without asking for an accelerator first (the viewer, when Auto picks
/// the CPU) works its camera out once too.
#[test]
fn a_frame_drawn_straight_on_the_cpu_runs_the_cameras_expressions_once() {
    let (p, cid, _) = moving_camera_comp(5);
    let host = CameraCounting(std::sync::atomic::AtomicUsize::new(0));
    let mut r = Renderer::new(&p, &NoFootage, RenderOpts::default());
    r.expr = Some(&host);
    r.comp_frame_cpu(cid, Tick::from_seconds_f64(0.5));
    assert_eq!(host.0.load(std::sync::atomic::Ordering::Relaxed), 1);
}

/// The same lag in playback: each 3D layer of a rendered frame asked for the camera again. A
/// frame of five 3D layers now runs the camera's expressions as often as a frame of one.
#[test]
fn a_rendered_frame_runs_the_cameras_expressions_once_however_many_3d_layers() {
    let runs = |n: usize| {
        let (p, cid, _) = moving_camera_comp(n);
        let host = CameraCounting(std::sync::atomic::AtomicUsize::new(0));
        let mut r = Renderer::new(&p, &NoFootage, RenderOpts::default());
        r.expr = Some(&host);
        r.comp_frame(cid, Tick::from_seconds_f64(0.5));
        host.0.load(std::sync::atomic::Ordering::Relaxed)
    };
    let (one, five) = (runs(1), runs(5));
    assert!(one > 0, "the fixture must run the camera's expression");
    assert_eq!(five, one, "five 3D layers ran the camera's expressions {five} times, one layer {one}");
}

/// With motion blur each blurred 3D layer needs the camera at every sub-sample: the layers are
/// prepared on several threads at once, and each worked those cameras out again. The frame now
/// runs the camera's expressions as often with three blurred layers as with one.
#[test]
fn a_motion_blurred_frame_runs_the_cameras_expressions_once_per_sample() {
    let runs = |n: usize| {
        let (mut p, cid, _) = moving_camera_comp(n);
        let c = p.comp_mut(cid).unwrap();
        c.enable_motion_blur = true;
        for l in c.layers.iter_mut().filter(|l| l.switches.three_d) {
            l.switches.motion_blur = true;
        }
        let host = CameraCounting(std::sync::atomic::AtomicUsize::new(0));
        let mut r = Renderer::new(&p, &NoFootage, RenderOpts { motion_blur: true, ..RenderOpts::default() });
        r.expr = Some(&host);
        r.comp_frame(cid, Tick::from_seconds_f64(0.5));
        host.0.load(std::sync::atomic::Ordering::Relaxed)
    };
    let (one, three) = (runs(1), runs(3));
    assert!(one > 2, "the fixture must blur with several samples ({one} runs)");
    assert_eq!(three, one, "three blurred layers ran the camera's expressions {three} times, one layer {one}");
}

/// The viewer draws every camera's outline in each of its panes; each drawing ran the camera's
/// expressions again. Inside a scope its frame is worked out once, and an edited copy of the
/// layer (a drag's preview shares the id) is never answered from the memo.
#[test]
fn a_memo_remembers_a_cameras_frame_but_not_an_edited_copys() {
    use super::camera::memo;
    let (p, cid, _) = moving_camera_comp(1);
    let host = CameraCounting(std::sync::atomic::AtomicUsize::new(0));
    let count = || host.0.swap(0, std::sync::atomic::Ordering::Relaxed);
    let c = p.comp(cid).unwrap();
    let cam = c.layers.iter().find(|l| l.is_camera()).unwrap();
    let ctx = EvalCtx { expr: Some(&host), ..EvalCtx::new(&p, cid, c, Tick::from_seconds_f64(0.5)) };

    let fresh = super::camera::layer_frame(&ctx, cam);
    let per_call = count();
    assert!(per_call > 0, "the fixture must run the camera's expression");
    let _memo = EvalMemo::scope(&p);
    assert_eq!(super::camera::layer_frame(&ctx, cam), fresh);
    // The frame itself is kept, not only the values of the properties it is worked out from.
    let kept = memo::frame(&ctx, cam).and_then(|key| memo::get(key, &memo::mark(&ctx)));
    assert!(matches!(kept, Some(memo::Value::Frame(f)) if f == fresh), "the first call keeps the frame");
    for _ in 0..3 {
        assert_eq!(super::camera::layer_frame(&ctx, cam), fresh);
    }
    let runs = count();
    assert!(runs > 0 && runs <= per_call, "four outlines ran the camera's expressions at most once each ({runs}, {per_call} without the memo)");

    let mut moved = cam.clone();
    moved.props.prop_mut("transform/position").unwrap().value = Value::Vec3([0.0, 0.0, -300.0]);
    let (eye, _, _) = super::camera::layer_frame(&ctx, &moved);
    assert_ne!(eye, fresh.0, "the edited copy is evaluated, not answered with the stored frame");
}

/// A layer's expression-driven transform, read for every view, outline and handle of a frame,
/// runs its expression once inside a scope.
#[test]
fn a_frame_memo_runs_a_layers_expression_once() {
    struct Counting(std::sync::atomic::AtomicUsize);
    impl crate::ExprHost for Counting {
        fn eval(&self, ctx: &EvalCtx, _: &Layer, prop: &effectcraft_project::Property, value: &Value) -> Result<Value, String> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if prop.match_id == "position" {
                let mut v = value.as_vec3();
                v[0] += 30.0 * ctx.time.seconds();
                return Ok(Value::Vec3(v));
            }
            Ok(value.clone())
        }
    }
    let (mut p, cid, comp) = setup();
    let mut l = solid3(&mut p, &comp, [1.0, 0.0, 0.0], 40, 20, [50.0, 30.0, 0.0]);
    l.props.prop_mut("transform/position").unwrap().expr = Some(effectcraft_project::Expression { text: "wiggle".into(), enabled: true });
    p.comp_mut(cid).unwrap().layers.push(l);
    let host = Counting(std::sync::atomic::AtomicUsize::new(0));
    let count = || host.0.swap(0, std::sync::atomic::Ordering::Relaxed);
    let c = p.comp(cid).unwrap();
    let l = &c.layers[0];
    let ctx = EvalCtx { expr: Some(&host), ..EvalCtx::new(&p, cid, c, Tick::from_seconds_f64(0.5)) };
    let fresh = ctx.world_matrix(l);
    assert_eq!(count(), 1);
    {
        let _memo = EvalMemo::scope(&p);
        for _ in 0..6 {
            assert_eq!(ctx.world_matrix(l).0, fresh.0);
        }
        assert_eq!(count(), 1, "six reads, one run");
        let later = EvalCtx { time: Tick::from_seconds_f64(1.5), ..ctx };
        assert_ne!(later.world_matrix(l).0, fresh.0, "another time is another value");
        assert_eq!(count(), 1);
        let mut copy = l.clone();
        copy.props.prop_mut("transform/position").unwrap().value = Value::Vec3([0.0, 0.0, 0.0]);
        ctx.world_matrix(&copy);
        assert_eq!(count(), 1, "an edited copy of the layer is evaluated, never answered from the memo");
    }
    ctx.world_matrix(l);
    assert_eq!(count(), 1, "outside the scope it runs every time");
}

/// Finding out that a layer is the comp's own looks through the comp, so doing it for each read
/// of each expression-driven layer costs the square of the number of layers. Outside a scope it
/// is never asked, and inside one once per property, whatever the number of reads and times.
#[test]
fn a_memo_looks_for_a_layer_in_its_comp_once_per_scope_and_never_without_one() {
    struct Same;
    impl crate::ExprHost for Same {
        fn eval(&self, _: &EvalCtx, _: &Layer, _: &effectcraft_project::Property, value: &Value) -> Result<Value, String> {
            Ok(value.clone())
        }
    }
    const LAYERS: usize = 20;
    let (mut p, cid, comp) = setup();
    for i in 0..LAYERS {
        let mut l = solid3(&mut p, &comp, [1.0, 0.0, 0.0], 40, 20, [i as f64, 30.0, 0.0]);
        l.props.prop_mut("transform/position").unwrap().expr = Some(effectcraft_project::Expression { text: "value".into(), enabled: true });
        push(&mut p, cid, l);
    }
    let c = p.comp(cid).unwrap();
    let read_all = || {
        for (_, i) in (0..2).flat_map(|again| (0..3).map(move |i| (again, i))) {
            let ctx = EvalCtx { expr: Some(&Same), ..EvalCtx::new(&p, cid, c, Tick::from_seconds_f64(0.1 * i as f64)) };
            for l in &c.layers {
                ctx.world_matrix(l);
            }
        }
        super::camera::memo::SCANS.with(|n| n.replace(0))
    };
    assert_eq!(read_all(), 0, "no scope is open: nothing to look for");
    let _memo = EvalMemo::scope(&p);
    assert_eq!(read_all(), LAYERS, "once per property for two reads at each of three times");
}

/// A value worked out while another expression runs can be a stand-in (a circular reference
/// gets the keyframed value): it is used but never remembered, so a later read at the top
/// works the real value out.
#[test]
fn a_frame_memo_never_keeps_a_value_worked_out_inside_an_expression() {
    /// The opacity's expression reads the position (as `transform.position` would); while it
    /// runs the host is busy.
    struct Reading {
        runs: std::sync::atomic::AtomicUsize,
        depth: std::sync::atomic::AtomicUsize,
    }
    impl crate::ExprHost for Reading {
        fn eval(&self, ctx: &EvalCtx, layer: &Layer, prop: &effectcraft_project::Property, value: &Value) -> Result<Value, String> {
            use std::sync::atomic::Ordering::Relaxed;
            self.runs.fetch_add(1, Relaxed);
            if prop.match_id == "opacity" {
                self.depth.fetch_add(1, Relaxed);
                let pos = layer.props.prop("transform/position").map(|p| ctx.value(layer, p));
                self.depth.fetch_sub(1, Relaxed);
                return Ok(Value::Scalar(pos.map_or(0.0, |v| v.as_vec3()[0]) / 10.0));
            }
            Ok(value.clone())
        }
        fn busy(&self) -> bool {
            self.depth.load(std::sync::atomic::Ordering::Relaxed) > 0
        }
    }
    let (mut p, cid, comp) = setup();
    let mut l = solid3(&mut p, &comp, [1.0, 0.0, 0.0], 40, 20, [50.0, 30.0, 0.0]);
    for path in ["transform/position", "transform/opacity"] {
        l.props.prop_mut(path).unwrap().expr = Some(effectcraft_project::Expression { text: "e".into(), enabled: true });
    }
    p.comp_mut(cid).unwrap().layers.push(l);
    let host = Reading { runs: Default::default(), depth: Default::default() };
    let runs = || host.runs.swap(0, std::sync::atomic::Ordering::Relaxed);
    let c = p.comp(cid).unwrap();
    let l = &c.layers[0];
    let ctx = EvalCtx { expr: Some(&host), ..EvalCtx::new(&p, cid, c, Tick::ZERO) };
    let _memo = EvalMemo::scope(&p);
    let opacity = l.props.prop("transform/opacity").unwrap();
    let position = l.props.prop("transform/position").unwrap();
    assert_eq!(ctx.value(l, opacity).as_f64(), 5.0);
    assert_eq!(runs(), 2, "the opacity, and the position it read");
    ctx.value(l, opacity);
    assert_eq!(runs(), 0, "the opacity, worked out at the top, is remembered");
    ctx.value(l, position);
    assert_eq!(runs(), 1, "the position, worked out inside the opacity's expression, was not");
    ctx.value(l, position);
    assert_eq!(runs(), 0, "now worked out at the top, it is");
}

/// Camera expression runs for one rendered frame (at 0.5 s, motion blur on) of `p`.
fn camera_runs_of_a_blurred_frame(p: &Project, cid: ItemId) -> usize {
    let host = CameraCounting(std::sync::atomic::AtomicUsize::new(0));
    let mut r = Renderer::new(p, &NoFootage, RenderOpts { motion_blur: true, ..RenderOpts::default() });
    r.expr = Some(&host);
    r.comp_frame(cid, Tick::from_seconds_f64(0.5));
    host.0.load(std::sync::atomic::Ordering::Relaxed)
}

/// Before a frame's layers are prepared, the cameras they will ask for are worked out: the
/// frame's own and one per motion-blur sub-sample. A blurred 3D layer anywhere in the comp made
/// every frame work out the sub-sample cameras, also the frames it is not on: half the render
/// time of a stretch with nothing blurred on screen, under an expression-driven camera.
#[test]
fn a_frame_with_no_blurred_layer_on_screen_works_out_one_camera() {
    let runs = |blurred_later: bool| {
        let (mut p, cid, _) = moving_camera_comp(1);
        let comp = p.comp(cid).unwrap().clone();
        if blurred_later {
            // On screen from 1 s on: not at the frame rendered.
            let mut late = solid3(&mut p, &comp, [0.0, 1.0, 0.0], 40, 20, [60.0, 60.0, 0.0]);
            late.switches.motion_blur = true;
            late.in_point = Tick::from_seconds_f64(1.0);
            push(&mut p, cid, late);
        }
        p.comp_mut(cid).unwrap().enable_motion_blur = true;
        camera_runs_of_a_blurred_frame(&p, cid)
    };
    let (alone, with_later) = (runs(false), runs(true));
    assert!(alone > 0, "the fixture must run the camera's expression");
    assert_eq!(with_later, alone, "a blurred layer that is not on screen ran the camera's expressions {with_later} times, not {alone}");
}

/// A blurred 3D layer used as a track matte is drawn at every sub-sample too: its cameras are
/// the frame's, worked out once, as for a blurred layer that is on screen itself.
#[test]
fn a_blurred_3d_track_matte_uses_the_frames_sample_cameras() {
    let runs = |as_matte: bool| {
        let (mut p, cid, _) = moving_camera_comp(1);
        let comp = p.comp(cid).unwrap().clone();
        let mut blurred = solid3(&mut p, &comp, [1.0; 3], 80, 40, [100.0, 50.0, 0.0]);
        blurred.switches.motion_blur = true;
        let c = p.comp_mut(cid).unwrap();
        c.enable_motion_blur = true;
        if as_matte {
            blurred.switches.video = false;
            let fill = c.layers.iter_mut().find(|l| l.switches.three_d).unwrap();
            fill.track_matte = Some(effectcraft_project::TrackMatte { layer: blurred.id, kind: effectcraft_project::MatteKind::Alpha });
        }
        c.layers.push(blurred);
        camera_runs_of_a_blurred_frame(&p, cid)
    };
    let (on_screen, as_matte) = (runs(false), runs(true));
    assert!(on_screen > 2, "the fixture must blur with several samples ({on_screen} runs)");
    assert_eq!(as_matte, on_screen, "a blurred matte ran the camera's expressions {as_matte} times, a blurred layer on screen {on_screen}");
}

/// A host whose opacity expression reads the position (busy meanwhile), whose position
/// expression can be made to fail, and which counts its failures.
#[derive(Default)]
struct ReadingCounted {
    runs: std::sync::atomic::AtomicUsize,
    depth: std::sync::atomic::AtomicUsize,
    faults: std::sync::atomic::AtomicU64,
    position_fails: std::sync::atomic::AtomicBool,
}
impl crate::ExprHost for ReadingCounted {
    fn eval(&self, ctx: &EvalCtx, layer: &Layer, prop: &effectcraft_project::Property, value: &Value) -> Result<Value, String> {
        use std::sync::atomic::Ordering::Relaxed;
        self.runs.fetch_add(1, Relaxed);
        if prop.match_id == "opacity" {
            self.depth.fetch_add(1, Relaxed);
            let pos = layer.props.prop("transform/position").map(|p| ctx.value(layer, p));
            self.depth.fetch_sub(1, Relaxed);
            return Ok(Value::Scalar(pos.map_or(0.0, |v| v.as_vec3()[0]) / 10.0));
        }
        if self.position_fails.load(Relaxed) {
            self.faults.fetch_add(1, Relaxed);
            return Err("circular".into());
        }
        let mut v = value.as_vec3();
        v[0] += 20.0;
        Ok(Value::Vec3(v))
    }
    fn busy(&self) -> bool {
        self.depth.load(std::sync::atomic::Ordering::Relaxed) > 0
    }
    fn faults(&self) -> Option<u64> {
        Some(self.faults.load(std::sync::atomic::Ordering::Relaxed))
    }
}

/// A camera whose position and point of interest both read one shake expression worked that
/// expression out twice per camera, 17 cameras a blurred frame: a value worked out inside another
/// expression was never remembered, because a circular reference can hand back a stand-in there.
/// A host that counts its failed expressions shows when that happened: with none, the value is
/// the property's own and is remembered; with one, it is used once and worked out again.
#[test]
fn a_frame_memo_keeps_a_value_worked_out_inside_an_expression_unless_one_failed() {
    use std::sync::atomic::Ordering::Relaxed;
    let (mut p, cid, comp) = setup();
    let mut l = solid3(&mut p, &comp, [1.0, 0.0, 0.0], 40, 20, [50.0, 30.0, 0.0]);
    for path in ["transform/position", "transform/opacity"] {
        l.props.prop_mut(path).unwrap().expr = Some(effectcraft_project::Expression { text: "e".into(), enabled: true });
    }
    p.comp_mut(cid).unwrap().layers.push(l);
    let host = ReadingCounted::default();
    let runs = || host.runs.swap(0, Relaxed);
    let c = p.comp(cid).unwrap();
    let l = &c.layers[0];
    let at = |s: f64| EvalCtx { expr: Some(&host), ..EvalCtx::new(&p, cid, c, Tick::from_seconds_f64(s)) };
    let opacity = l.props.prop("transform/opacity").unwrap();
    let position = l.props.prop("transform/position").unwrap();
    let _memo = EvalMemo::scope(&p);

    let ctx = at(0.0);
    assert_eq!(ctx.value(l, opacity).as_f64(), 7.0);
    assert_eq!(runs(), 2, "the opacity, and the position it read");
    assert_eq!(ctx.value(l, position).as_vec3()[0], 70.0);
    assert_eq!(runs(), 0, "the position, worked out inside the opacity's expression with nothing failing, is remembered");

    // At another time the position's expression fails while the opacity reads it.
    let ctx = at(1.0);
    host.position_fails.store(true, Relaxed);
    assert_eq!(ctx.value(l, opacity).as_f64(), 5.0, "the reader gets the keyframed position");
    assert_eq!(runs(), 2);
    host.position_fails.store(false, Relaxed);
    assert_eq!(ctx.value(l, position).as_vec3()[0], 70.0, "the stand-in was not remembered");
    assert_eq!(runs(), 1);

    // The opacity worked out at 1 s, at the top, with the position's stand-in under it, is the
    // frame's opacity there: later reads at the top get it as it was.
    assert_eq!(ctx.value(l, opacity).as_f64(), 5.0);
    assert_eq!(runs(), 0, "at the top it is remembered");

    // The failed expression itself is not remembered, at the top either: its next read asks
    // the host again.
    let ctx = at(1.5);
    host.position_fails.store(true, Relaxed);
    assert_eq!(ctx.value(l, position).as_vec3()[0], 50.0);
    assert_eq!(runs(), 1);
    host.position_fails.store(false, Relaxed);
    assert_eq!(ctx.value(l, position).as_vec3()[0], 70.0, "the failed read's stand-in was not remembered");
    assert_eq!(runs(), 1);
}

/// A value whose evaluation read a file (an expression that samples footage) is worked out for
/// every reader: each reader's read log has to learn of the file. The memo told read logs apart
/// by their address, and a log that took the place of an earlier one got that one's answer
/// without the file.
#[test]
fn a_memo_never_keeps_a_value_that_read_a_file() {
    use crate::reads::{FileStamp, ReadFile, ReadLog};
    struct Sampling;
    impl crate::ExprHost for Sampling {
        fn eval(&self, ctx: &EvalCtx, _: &Layer, _: &effectcraft_project::Property, value: &Value) -> Result<Value, String> {
            if let Some(log) = ctx.reads {
                log.note(ReadFile::new("/footage/plate.mov", FileStamp::Native { len: 1, modified: Some(7) }));
            }
            Ok(value.clone())
        }
    }
    let (mut p, cid, comp) = setup();
    let mut l = solid3(&mut p, &comp, [1.0, 0.0, 0.0], 40, 20, [50.0, 30.0, 0.0]);
    l.props.prop_mut("transform/position").unwrap().expr = Some(effectcraft_project::Expression { text: "samples".into(), enabled: true });
    p.comp_mut(cid).unwrap().layers.push(l);
    let c = p.comp(cid).unwrap();
    let l = &c.layers[0];
    let position = l.props.prop("transform/position").unwrap();
    let _memo = EvalMemo::scope(&p);
    let mut log = ReadLog::new();
    for round in 0..3 {
        let ctx = EvalCtx { expr: Some(&Sampling), reads: Some(&log), ..EvalCtx::new(&p, cid, c, Tick::ZERO) };
        ctx.value(l, position);
        assert_eq!(log.files().len(), 1, "read {round}: the reader's log names the file");
        // The next reader's log, where this one was.
        log = ReadLog::new();
    }
}

/// A failed expression gives its reader the keyframed value for that read only. The next read
/// asks the host again, as it does without the memo: the failure may have been a spent work
/// budget.
#[test]
fn a_memo_never_keeps_the_stand_in_of_a_failed_expression() {
    struct FailsOnce(std::sync::atomic::AtomicUsize);
    impl crate::ExprHost for FailsOnce {
        fn eval(&self, _: &EvalCtx, _: &Layer, _: &effectcraft_project::Property, _: &Value) -> Result<Value, String> {
            if self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed) == 0 { Err("out of time".into()) } else { Ok(Value::Vec3([7.0, 8.0, 9.0])) }
        }
    }
    let (mut p, cid, comp) = setup();
    let mut l = solid3(&mut p, &comp, [1.0, 0.0, 0.0], 40, 20, [50.0, 30.0, 0.0]);
    l.props.prop_mut("transform/position").unwrap().expr = Some(effectcraft_project::Expression { text: "slow".into(), enabled: true });
    p.comp_mut(cid).unwrap().layers.push(l);
    let c = p.comp(cid).unwrap();
    let l = &c.layers[0];
    let position = l.props.prop("transform/position").unwrap();
    let host = FailsOnce(std::sync::atomic::AtomicUsize::new(0));
    let ctx = EvalCtx { expr: Some(&host), ..EvalCtx::new(&p, cid, c, Tick::ZERO) };
    let _memo = EvalMemo::scope(&p);
    assert_eq!(ctx.value(l, position), Value::Vec3([50.0, 30.0, 0.0]), "the failed read gets the keyframed value");
    assert_eq!(ctx.value(l, position), Value::Vec3([7.0, 8.0, 9.0]), "the next read gets the expression's value");
    assert_eq!(ctx.value(l, position), Value::Vec3([7.0, 8.0, 9.0]));
    assert_eq!(host.0.load(std::sync::atomic::Ordering::Relaxed), 2, "and that one is kept");
}

/// A frame with no 3D layer on screen asks for no camera: a 3D layer that starts later does not
/// make the frames before it run the camera's expressions.
#[test]
fn a_frame_with_no_3d_layer_on_screen_works_out_no_camera() {
    let (mut p, cid, _) = moving_camera_comp(1);
    let comp = p.comp(cid).unwrap().clone();
    let mut flat = solid3(&mut p, &comp, [0.0, 1.0, 0.0], 40, 20, [60.0, 60.0, 0.0]);
    flat.switches.three_d = false;
    push(&mut p, cid, flat);
    for l in &mut p.comp_mut(cid).unwrap().layers {
        if l.is_3d() && !l.is_camera() {
            l.in_point = Tick::from_seconds_f64(1.0);
        }
    }
    let host = CameraCounting(std::sync::atomic::AtomicUsize::new(0));
    let mut r = Renderer::new(&p, &NoFootage, RenderOpts::default());
    r.expr = Some(&host);
    r.comp_frame(cid, Tick::from_seconds_f64(0.5));
    assert_eq!(host.0.load(std::sync::atomic::Ordering::Relaxed), 0, "the frame at 0.5 s draws the 2D solid only");
    r.comp_frame(cid, Tick::from_seconds_f64(1.5));
    assert!(host.0.load(std::sync::atomic::Ordering::Relaxed) > 0, "control: once the 3D solid is on screen the camera is asked for");
}

/// A camera, or a camera's frame, built on the stand-in of a failed expression is not kept
/// either: the next reader works it out again, as it does without the memo.
#[test]
fn a_memo_never_keeps_a_camera_built_on_a_failed_expressions_stand_in() {
    /// The camera's position expression fails the first time it runs, then moves the camera.
    struct FailsOnce(std::sync::atomic::AtomicUsize);
    impl crate::ExprHost for FailsOnce {
        fn eval(&self, _: &EvalCtx, layer: &Layer, prop: &effectcraft_project::Property, value: &Value) -> Result<Value, String> {
            if !layer.is_camera() || prop.match_id != "position" {
                return Ok(value.clone());
            }
            if self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed) == 0 {
                return Err("out of time".into());
            }
            let mut v = value.as_vec3();
            v[0] += 100.0;
            Ok(Value::Vec3(v))
        }
    }
    let (p, cid, _) = moving_camera_comp(1);
    let c = p.comp(cid).unwrap();
    let cam = c.layers.iter().find(|l| l.is_camera()).unwrap();
    let _memo = EvalMemo::scope(&p);

    let host = FailsOnce(std::sync::atomic::AtomicUsize::new(0));
    let ctx = EvalCtx { expr: Some(&host), ..EvalCtx::new(&p, cid, c, Tick::ZERO) };
    let stand_in = super::camera::layer_frame(&ctx, cam);
    let moved = super::camera::layer_frame(&ctx, cam);
    assert!((moved.0.x - stand_in.0.x - 100.0).abs() < 1e-9, "the frame after a failed one is worked out again: {stand_in:?}, then {moved:?}");
    assert_eq!(super::camera::layer_frame(&ctx, cam), moved);
    assert_eq!(host.0.load(std::sync::atomic::Ordering::Relaxed), 2, "and that one is kept");

    let host = FailsOnce(std::sync::atomic::AtomicUsize::new(0));
    let ctx = EvalCtx { expr: Some(&host), ..EvalCtx::new(&p, cid, c, Tick::from_seconds_f64(1.0)) };
    let stand_in = active_camera(&ctx);
    let moved = active_camera(&ctx);
    assert!((moved.eye.x - stand_in.eye.x - 100.0).abs() < 1e-9, "the camera after a failed one is worked out again");
    assert_eq!(active_camera(&ctx).eye, moved.eye);
    assert_eq!(host.0.load(std::sync::atomic::Ordering::Relaxed), 2, "and that one is kept");
}

/// A called-off frame reads no footage, so what an expression makes of it is a stand-in. The
/// memo keeps neither that value nor a camera built on it: the next good read of the same
/// snapshot works both out again.
#[test]
fn a_memo_keeps_nothing_worked_out_while_the_footage_was_called_off() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
    /// Moves the camera right when its footage can be read.
    struct Sampling;
    impl crate::ExprHost for Sampling {
        fn eval(&self, ctx: &EvalCtx, layer: &Layer, prop: &effectcraft_project::Property, value: &Value) -> Result<Value, String> {
            if !layer.is_camera() || prop.match_id != "position" || ctx.footage.is_some_and(|f| f.called_off()) {
                return Ok(value.clone());
            }
            let mut v = value.as_vec3();
            v[0] += 100.0;
            Ok(Value::Vec3(v))
        }
    }
    let (p, cid, _) = moving_camera_comp(1);
    let c = p.comp(cid).unwrap();
    let cam = c.layers.iter().find(|l| l.is_camera()).unwrap();
    let position = cam.props.prop("transform/position").unwrap();
    let cancel = Arc::new(AtomicBool::new(true));
    let source = crate::CancellableFootage { inner: &NoFootage, cancel: cancel.clone(), pictured: None };
    let ctx = EvalCtx { expr: Some(&Sampling), footage: Some(&source), ..EvalCtx::new(&p, cid, c, Tick::ZERO) };
    let _memo = EvalMemo::scope(&p);
    let off = active_camera(&ctx);
    cancel.store(false, Relaxed);
    let good = active_camera(&ctx);
    assert!(good.eye.x > off.eye.x, "the camera is worked out again: {:?}, then {:?}", off.eye, good.eye);
    assert!((ctx.value(cam, position).as_vec3()[0] - good.eye.x).abs() < 1e-9, "and so is the position under it");
}

/// #3845: each pane of a 2- or 4-view layout is a layout position; the active one's view is
/// `current`, so activating another pane moves no view, and the layouts show positions 0 and 3
/// (2 views), all four, or the active one alone.
#[test]
fn positions_activate_without_moving_views() {
    let mut vs = Views3D::default();
    assert_eq!(vs.active(), 3);
    assert_eq!([0, 1, 2, 3].map(|p| vs.view_at(p)), [View3D::Top, View3D::Front, View3D::Right, View3D::ActiveCamera]);
    vs.activate(0);
    assert_eq!((vs.active(), vs.current), (0, View3D::Top));
    assert_eq!([0, 1, 2, 3].map(|p| vs.view_at(p)), [View3D::Top, View3D::Front, View3D::Right, View3D::ActiveCamera]);
    vs.set_view_at(0, View3D::Left);
    assert_eq!((vs.current, vs.last), (View3D::Left, View3D::Top), "the active position's view is `current`");
    vs.set_view_at(3, View3D::Custom2);
    assert_eq!((vs.current, vs.view_at(3)), (View3D::Left, View3D::Custom2), "another position leaves `current` alone");
    vs.activate(3);
    assert_eq!((vs.current, vs.view_at(0)), (View3D::Custom2, View3D::Left));
    vs.activate(4);
    assert_eq!(vs.active(), 3, "no position 4");
    assert_eq!(vs.shown(1), vec![3]);
    assert_eq!(vs.shown(2), vec![0, 3]);
    assert_eq!(vs.shown(4), vec![0, 1, 2, 3]);
    vs.activate(1);
    assert_eq!(vs.shown(1), vec![1], "one view shows the active position");
}

// ---- the eight camera tools (#2586): pivots of the Cursor / Scene / Camera POI variants

const CW: f64 = 1920.0;
const CH: f64 = 1080.0;

/// Returns the rig of the default Custom View 1 camera in a comp of size `CW` by `CH`.
fn custom_rig() -> Rig {
    Rig::from_view(&default_view_cam(View3D::Custom1, CW, CH))
}

/// Projects the world point `p` through the rig's camera to comp pixels; panics when the point is behind the camera.
fn screen(r: &Rig, p: Vec3) -> effectcraft_geom::Vec2 {
    r.state().project(CW, CH, p).expect("in front of the camera")
}

/// Checks that orbiting about the point of interest equals the plain orbit step.
#[test]
fn orbit_around_camera_poi_is_orbit_about_the_poi() {
    let (mut a, mut b) = (custom_rig(), custom_rig());
    a.orbit(25.0, -10.0);
    b.orbit_about(b.poi, 25.0, -10.0);
    assert!((a.eye - b.eye).length() < 1e-6, "{:?} vs {:?}", a.eye, b.eye);
    assert!((a.poi - b.poi).length() < 1e-9);
}

/// Checks that orbiting about a pivot keeps the pivot's distance and screen position while the point of interest turns too, and that a NaN pivot is ignored.
#[test]
fn orbit_around_a_pivot_keeps_it_on_screen_and_turns_the_whole_camera() {
    let mut r = custom_rig();
    // A pivot well off the point of interest (the cursor over a layer, or the scene's centre).
    let pivot = r.poi + vec3(300.0, -120.0, 400.0);
    let (s0, de, dp, poi0) = (screen(&r, pivot), (r.eye - pivot).length(), (r.poi - pivot).length(), r.poi);
    r.orbit_about(pivot, 30.0, -12.0);
    let s1 = screen(&r, pivot);
    assert!((s1.x - s0.x).abs() < 1e-6 && (s1.y - s0.y).abs() < 1e-6, "{s0:?} → {s1:?}");
    assert!(((r.eye - pivot).length() - de).abs() < 1e-6);
    assert!(((r.poi - pivot).length() - dp).abs() < 1e-6);
    // Unlike Orbit Around Camera POI, the point of interest goes round too.
    assert!((r.poi - poi0).length() > 10.0);
    // Pitch stops short of the poles; a pivot that is not a number leaves the camera alone.
    r.orbit_about(pivot, 0.0, 500.0);
    let off = r.eye - r.poi;
    assert!(off.y.abs() / off.length() < 0.9999);
    let before = r;
    r.orbit_about(vec3(f64::NAN, 0.0, 0.0), 10.0, 10.0);
    assert_eq!(r, before);
}

/// Checks that Pan Under Cursor, unlike Pan Camera POI, falls back to the POI depth behind the camera.
#[test]
fn pan_under_cursor_keeps_the_aim_and_scales_by_depth() {
    // A point nearer than the point of interest: Pan Camera POI moves it by less than the drag.
    let r0 = custom_rig();
    let at = r0.eye + (r0.poi - r0.eye) * 0.3 + vec3(40.0, 25.0, 0.0);
    let s0 = screen(&r0, at);
    let mut r = r0;
    r.pan_at(30.0, -12.0, at);
    assert!(((r.eye - r.poi) - (r0.eye - r0.poi)).length() < 1e-9, "the aim is kept");
    let mut target = r0;
    target.pan(30.0, -12.0);
    let st = screen(&target, at);
    assert!((st.x - s0.x - 30.0).abs() > 1.0, "Pan Camera POI scales by the POI depth");
    // A point behind the camera falls back to the point of interest's depth.
    let mut back = r0;
    back.pan_at(30.0, -12.0, r0.eye - (r0.poi - r0.eye));
    assert!((back.eye - target.eye).length() < 1e-9);
}

/// Checks that both cursor dollies keep the point under the cursor fixed and that Dolly to Cursor stops short of it.
#[test]
fn dolly_towards_and_to_cursor_move_along_the_cursor_ray() {
    let r0 = custom_rig();
    let target = r0.poi + vec3(-200.0, 90.0, 150.0);
    let (s0, d0) = (screen(&r0, target), (r0.eye - target).length());
    let mut r = r0;
    r.dolly_towards(150.0, target, false);
    let s1 = screen(&r, target);
    assert!((s1.x - s0.x).abs() < 1e-6 && (s1.y - s0.y).abs() < 1e-6, "the point under the cursor stays put");
    assert!(((r.eye - target).length() - (d0 - 150.0)).abs() < 1e-6);
    assert!(((r.eye - r.poi) - (r0.eye - r0.poi)).length() < 1e-9, "the aim is kept");
    // Dolly Towards Cursor goes on past the point; Dolly to Cursor stops just short of it.
    let mut past = r0;
    past.dolly_towards(d0 + 500.0, target, false);
    assert!(((past.eye - target).length() - 500.0).abs() < 1e-6);
    let mut to = r0;
    to.dolly_towards(d0 + 500.0, target, true);
    assert!(((to.eye - target).length() - 1.0).abs() < 1e-6);
    to.dolly_towards(50.0, target, true);
    assert!(((to.eye - target).length() - 1.0).abs() < 1e-6, "no further");
    // Backwards is not limited.
    to.dolly_towards(-100.0, target, true);
    assert!(((to.eye - target).length() - 101.0).abs() < 1e-6);
}

/// A Dolly Towards Cursor drag is many small steps towards one point: past the point it keeps
/// going forward instead of turning back towards it.
#[test]
fn dolly_towards_cursor_keeps_going_past_the_point() {
    let r0 = custom_rig();
    let target = r0.poi + vec3(-200.0, 90.0, 150.0);
    let f = (r0.poi - r0.eye).normalize();
    let d0 = (r0.eye - target).length();
    let mut r = r0;
    let mut last = r.eye.dot(f);
    let steps = (d0 / 50.0) as usize + 40;
    for _ in 0..steps {
        r.dolly_towards(50.0, target, false);
        let now = r.eye.dot(f);
        assert!(now > last + 1.0, "the drag turned back at {:?}", r.eye);
        last = now;
    }
    assert!((r.eye - target).length() > 1000.0, "well past the point");
}

/// Checks that Dolly to Camera POI leaves the camera in place when it is already within a pixel of the point.
#[test]
fn dolly_to_camera_poi_never_backs_off_when_closer_than_a_pixel() {
    let mut r = custom_rig();
    let f = (r.poi - r.eye).normalize();
    r.eye = r.poi - f * 0.5;
    let eye = r.eye;
    r.dolly(10.0, false);
    assert!((r.eye - eye).length() < 1e-12, "{:?}", r.eye);
}

/// Checks that every camera tool keeps the rig finite for degenerate cameras, pivots and targets.
#[test]
fn camera_tools_never_produce_nan_cameras() {
    let nan_free = |r: &Rig| assert!(r.is_finite(), "{r:?}");
    // Eye on the point of interest, zero zoom, and pivots / targets on the eye.
    let mut r = Rig { eye: vec3(10.0, 20.0, 30.0), poi: vec3(10.0, 20.0, 30.0), zoom: 0.0, ortho: false };
    r.orbit(10.0, 10.0);
    nan_free(&r);
    r.orbit_about(r.eye, 10.0, 10.0);
    nan_free(&r);
    r.pan_at(5.0, 5.0, r.eye);
    nan_free(&r);
    r.dolly_towards(10.0, r.eye, false);
    nan_free(&r);
    r.dolly_towards(10.0, r.eye, true);
    nan_free(&r);
    r.dolly(10.0, false);
    nan_free(&r);
    // Looking straight down: orbiting about a pivot still has an axis to pitch about.
    let mut down = Rig { eye: vec3(0.0, -500.0, 0.0), poi: Vec3::ZERO, zoom: 800.0, ortho: false };
    down.orbit_about(vec3(50.0, 0.0, 50.0), 20.0, -30.0);
    nan_free(&down);
    let cam = down.state();
    nan_free(&Rig { eye: super::camera::point_under(&cam, CW, CH, [10.0, 10.0], &[], down.poi), ..down });
}

/// #3259 review: a layer between the eye and the near plane is not on screen, so it is not under
/// the cursor; the layer behind it is. An orthographic camera has no such cut.
#[test]
fn a_layer_nearer_than_the_near_plane_is_not_under_the_cursor() {
    let r = Rig::from_view(&default_view_cam(View3D::Default, CW, CH));
    let cam = r.state();
    let quad = [vec3(0.0, 0.0, 0.0), vec3(CW, 0.0, 0.0), vec3(CW, CH, 0.0), vec3(0.0, CH, 0.0)];
    // A big plane 0.5 in front of the eye (the near plane is 1).
    let (f, rt, dn) = (cam.forward(), cam.right(), cam.down());
    let c = cam.eye + f * 0.5;
    let inside = [c - rt * 1e5 - dn * 1e5, c + rt * 1e5 - dn * 1e5, c + rt * 1e5 + dn * 1e5, c - rt * 1e5 + dn * 1e5];
    let p = super::camera::point_under(&cam, CW, CH, [960.0, 540.0], &[quad, inside], r.poi);
    assert!(cam.depth(p) > 1.0 && (p - vec3(960.0, 540.0, 0.0)).length() < 1e-6, "the layer behind it is picked: {p:?}");
}

/// Checks that the point under the cursor lies on the nearest layer it hits, else at the POI depth.
#[test]
fn the_point_under_the_cursor_is_on_the_layer_it_hits() {
    let r = Rig::from_view(&default_view_cam(View3D::Default, CW, CH));
    let cam = r.state();
    // A comp-sized layer at z = 0 maps 1:1 to the default camera's pixels.
    let quad = [vec3(0.0, 0.0, 0.0), vec3(CW, 0.0, 0.0), vec3(CW, CH, 0.0), vec3(0.0, CH, 0.0)];
    let p = super::camera::point_under(&cam, CW, CH, [100.0, 200.0], &[quad], r.poi);
    assert!((p - vec3(100.0, 200.0, 0.0)).length() < 1e-6, "{p:?}");
    // The nearer of two layers wins.
    let near: [Vec3; 4] = quad.map(|c| c + vec3(0.0, 0.0, -300.0));
    let p = super::camera::point_under(&cam, CW, CH, [960.0, 540.0], &[quad, near], r.poi);
    assert!((p.z + 300.0).abs() < 1e-6, "{p:?}");
    // Off every layer: the cursor's point at the depth of the point of interest.
    let small = [vec3(0.0, 0.0, 0.0), vec3(10.0, 0.0, 0.0), vec3(10.0, 10.0, 0.0), vec3(0.0, 10.0, 0.0)];
    let off = r.poi + vec3(0.0, 0.0, 200.0);
    let p = super::camera::point_under(&cam, CW, CH, [1500.0, 700.0], &[small], off);
    assert!((cam.depth(p) - cam.depth(off)).abs() < 1e-6);
    let s = cam.project(CW, CH, p).unwrap();
    assert!((s.x - 1500.0).abs() < 1e-6 && (s.y - 700.0).abs() < 1e-6, "{s:?}");
    // The scene's centre is the middle of the box around the points.
    let c = super::camera::bounds_center(&[vec3(0.0, 0.0, 0.0), vec3(100.0, 50.0, -40.0), vec3(20.0, 10.0, 60.0)]).unwrap();
    assert!((c - vec3(50.0, 25.0, 10.0)).length() < 1e-12);
    assert!(super::camera::bounds_center(&[]).is_none());
}

/// A motion-blurred 3D layer that leaves the frame during the shutter: each sub-sample keeps its
/// share of the requested count, so the one sub-sample that sees a pixel doesn't take the weight
/// of the sub-samples that fell outside the frame.
#[test]
fn a_blurred_plane_leaving_the_frame_keeps_each_samples_share() {
    let (mut p, cid, comp) = setup();
    let mut l = solid3(&mut p, &comp, [1.0; 3], 10, 10, [100.0, 50.0, 0.0]);
    l.switches.motion_blur = true;
    // Over the shutter at frame ¼ (frames 0 to ½) the solid sweeps x 100 → 1600: the first
    // sub-sample is at x 100, the second at the right edge, the rest beyond it.
    l.props.prop_mut("transform/position").unwrap().keys = vec![
        effectcraft_keyframe::Keyframe::new(Tick::ZERO, Value::Vec3([100.0, 50.0, 0.0])),
        effectcraft_keyframe::Keyframe::new(FrameRate::FPS_30.tick_of(1), Value::Vec3([3100.0, 50.0, 0.0])),
    ];
    push(&mut p, cid, l);
    let samples = comp.motion_blur_samples as f32;
    let img = Renderer::new(&p, &NoFootage, RenderOpts { motion_blur: true, ..Default::default() }).comp_frame(cid, Tick::from_seconds_f64(0.25 / 30.0));
    let a = img.get(100, 50)[3];
    assert!(a > 0.0 && a < 2.0 / samples, "one of {samples} sub-samples covers the pixel: alpha {a}");
}
