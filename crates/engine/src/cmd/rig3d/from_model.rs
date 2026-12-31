//! Create Cameras / Lights / Nulls from 3D Model: layers that stand where a scene's cameras,
//! lights and objects are, keyed through the animation their model layer plays.

use std::collections::{HashMap, HashSet};

use effectcraft_keyframe::{Interp, Keyframe};
use effectcraft_model::motion::NodeMotion;
use effectcraft_model::{CameraProjection, Model, ModelCamera, ModelLight, ModelLightKind};
use effectcraft_project::Node;
use effectcraft_render::three_d::adv::scene::ModelClock;
use effectcraft_time::Tick;

use super::{
    AutoOrient, Comp, EngineError, Env, EvalCtx, ItemKind, KV, Layer, LayerSource, LightKind, Mat4, Project, Result, Session, Value, Vec3, arr, b_p, bad,
    build, camera, comp_id, insert_layer, json, model_layers, model_to_layer, set, vec3,
};

/// The most positions one command keys, over all the layers it makes.
const MAX_POSES: usize = 200_000;

#[derive(Clone, Copy, PartialEq)]
enum Want {
    Cameras,
    Lights,
    Nulls,
}

/// What stands at a node of the model.
#[derive(Clone)]
enum Subject {
    Camera(ModelCamera),
    Light(ModelLight),
    Null(String),
}

/// Where a node is in the composition at `time` (comp time).
struct Pose {
    time: Tick,
    eye: Vec3,
    /// The way a camera or light at the node looks, and its picture's down.
    fwd: Vec3,
    down: Vec3,
    /// Size along the node's own axes; the first is negative for a mirrored node.
    scale: Vec3,
    /// The animation started over (or another clip took over) since the pose before.
    cut: bool,
}

impl Pose {
    fn new(time: Tick, w: Mat4, cut: bool) -> Pose {
        let axis = |x, y, z| w.apply_vec(vec3(x, y, z));
        let (right, up, back) = (axis(1.0, 0.0, 0.0), axis(0.0, 1.0, 0.0), axis(0.0, 0.0, 1.0));
        let mirrored = right.cross(up).dot(back) < 0.0;
        Pose {
            time,
            eye: w.apply(Vec3::ZERO),
            fwd: (back * -1.0).normalize(),
            down: (up * -1.0).normalize(),
            scale: vec3(if mirrored { -right.length() } else { right.length() }, up.length(), back.length()),
            cut,
        }
    }
    fn finite(&self) -> bool {
        [self.eye, self.fwd, self.down, self.scale].iter().all(|v| v.x.is_finite() && v.y.is_finite() && v.z.is_finite())
    }
    /// Orientation of a layer that faces the way the node looks.
    fn orientation(&self) -> [f64; 3] {
        arr(camera::basis_rotation(self.fwd, self.down).orientation_angles())
    }
    /// Whether a camera aimed by its Point of Interest alone shows the same picture.
    fn level(&self) -> bool {
        let m = camera::basis_rotation(self.fwd, vec3(0.0, 1.0, 0.0));
        m.apply_vec(vec3(0.0, 1.0, 0.0)).dot(self.down) > 1.0 - 1e-6
    }
}

/// Whether the layer (or a layer it follows) is placed differently at different times.
fn layer_moves(comp: &Comp, layer: &Layer) -> bool {
    let varies = |l: &Layer| {
        l.auto_orient == AutoOrient::TowardsCamera
            || l.transform().is_some_and(|t| t.any_prop(&mut |p| p.is_animated() || p.has_expression()))
            || l.props.prop("geometryOptions/unitScale").is_some_and(|p| p.is_animated() || p.has_expression())
    };
    let mut at = Some(layer);
    for _ in 0..=comp.layers.len() {
        let Some(l) = at else { return false };
        if varies(l) {
            return true;
        }
        at = l.parent.and_then(|p| comp.layer(p));
    }
    false
}

/// The frames a model layer is shown on.
fn frames(comp: &Comp, layer: &Layer) -> std::ops::Range<i64> {
    let fr = comp.frame_rate;
    let (from, to) = (layer.in_point.max(Tick::ZERO), layer.out_point.min(comp.duration));
    let up = |t: Tick| fr.frame_at(t) + i64::from(fr.tick_of(fr.frame_at(t)) < t);
    up(from)..up(to)
}

/// Where `motion` puts its node in the composition at the context's time, and how often each of
/// its clips has started over.
fn place(ctx: &EvalCtx, layer: &Layer, m: &Model, motion: &NodeMotion) -> (Mat4, Vec<i64>) {
    let clock = ModelClock::of(ctx, layer);
    let of = |clip: usize| clock.time_in(m.animations.get(clip).map_or(0.0, |a| a.duration()));
    let unit = layer.props.sub("geometryOptions").map_or(1.0, |g| ctx.f(layer, g, "unitScale", 1.0));
    let world = ctx.world_matrix(layer) * model_to_layer(unit) * motion.world(&|c| of(c).0);
    (world, motion.clips().map(|c| of(c).1).collect())
}

/// Key `path` with `values`, or set it when they are all the same. Between two poses the value
/// goes straight from one to the other; before a cut it holds. Keys inside a still stretch are
/// left out.
fn key(l: &mut Layer, path: &str, poses: &[Pose], value: impl Fn(&Pose) -> KV) {
    let same = |a: &KV, b: &KV| a.components().iter().zip(b.components()).all(|(x, y)| (x - y).abs() < 1e-6);
    let values: Vec<KV> = poses.iter().map(value).collect();
    let Some(first) = values.first() else { return };
    set(l, path, first.clone());
    if values.iter().all(|v| same(v, first)) {
        return;
    }
    let cut = |i: usize| poses.get(i).is_some_and(|p| p.cut);
    let mut keys = vec![];
    for (i, v) in values.iter().enumerate() {
        let inside = i > 0 && i + 1 < values.len() && !cut(i) && !cut(i + 1) && same(v, &values[i - 1]) && same(v, &values[i + 1]);
        if !inside {
            let mut k = Keyframe { spatial_auto: false, ..Keyframe::new(l.layer_time(poses[i].time), v.clone()) };
            if cut(i + 1) {
                k.out_interp = Interp::Hold;
            }
            keys.push(k);
        }
    }
    if let Some(pr) = l.props.prop_mut(path) {
        pr.keys = keys;
    }
}

fn camera_layer(proj: &mut Project, c: &Comp, mc: &ModelCamera, poses: &[Pose]) -> Layer {
    let zoom = match mc.projection {
        CameraProjection::Perspective { yfov, .. } => c.height as f64 * 0.5 / (yfov * 0.5).tan(),
        // Orthographic cameras become perspective ones framing the same height.
        CameraProjection::Orthographic { .. } => effectcraft_geom::default_camera_zoom(c.width as f64),
    };
    let mut l = build::layer(proj, c, &c.unique_layer_name(&mc.name), LayerSource::Camera, (c.width, c.height), None);
    key(&mut l, "transform/position", poses, |p| KV::Vec3(arr(p.eye)));
    if poses.iter().all(Pose::level) {
        key(&mut l, "transform/poi", poses, |p| KV::Vec3(arr(p.eye + p.fwd * zoom)));
    } else {
        // A Point of Interest can't tilt the picture: turn the camera itself.
        l.auto_orient = AutoOrient::Off;
        if let Some(tr) = l.props.sub_mut("transform") {
            tr.children.retain(|n| !matches!(n, Node::Prop(p) if p.match_id == "poi"));
        }
        key(&mut l, "transform/orientation", poses, |p| KV::Vec3(p.orientation()));
    }
    set(&mut l, "cameraOptions/zoom", KV::Scalar(zoom));
    set(&mut l, "cameraOptions/focusDistance", KV::Scalar(zoom));
    l
}

fn light_layer(proj: &mut Project, c: &Comp, light: &ModelLight, poses: &[Pose]) -> Layer {
    let kind = match light.kind {
        ModelLightKind::Directional => LightKind::Parallel,
        ModelLightKind::Point => LightKind::Point,
        ModelLightKind::Spot { .. } => LightKind::Spot,
    };
    let mut l = build::layer(proj, c, &c.unique_layer_name(&light.name), LayerSource::Light { kind }, (c.width, c.height), None);
    let far = c.width.max(c.height) as f64;
    key(&mut l, "transform/position", poses, |p| KV::Vec3(arr(p.eye)));
    key(&mut l, "transform/poi", poses, |p| KV::Vec3(arr(p.eye + p.fwd * far)));
    let col = light.color;
    set(&mut l, "lightOptions/color", KV::Color([col[0], col[1], col[2], 1.0]));
    // Intensity: 1 unit of the file (lux / candela) = 100%.
    set(&mut l, "lightOptions/intensity", KV::Scalar((light.intensity * 100.0).clamp(0.0, 1000.0)));
    if let ModelLightKind::Spot { inner, outer } = light.kind {
        set(&mut l, "lightOptions/coneAngle", KV::Scalar((outer * 2.0).to_degrees().clamp(0.0, 180.0)));
        set(&mut l, "lightOptions/coneFeather", KV::Scalar(((1.0 - inner / outer.max(1e-9)) * 100.0).clamp(0.0, 100.0)));
    }
    if let Some(r) = light.range {
        set(&mut l, "lightOptions/falloff", KV::Enum(1));
        set(&mut l, "lightOptions/falloffDistance", KV::Scalar(r * 100.0));
    }
    l
}

/// A 3D null that rides on an object: what is parented to it moves, turns and grows with it.
fn null_layer(proj: &mut Project, c: &Comp, name: &str, poses: &[Pose]) -> Layer {
    let mut l = build::layer(proj, c, &c.unique_layer_name(name), LayerSource::Null, (c.width, c.height), None);
    l.switches.three_d = true;
    l.switches.video = true;
    // A layer parented to it stands on the object at Position 0, 0, 0.
    set(&mut l, "transform/anchor", KV::Vec3([0.0; 3]));
    // 100 % is the object at its largest, so an object that grows from nothing has a size too.
    let most = poses.iter().fold(Vec3::ZERO, |m, p| vec3(m.x.max(p.scale.x.abs()), m.y.max(p.scale.y), m.z.max(p.scale.z)));
    let pct = |v: f64, m: f64| if m > 1e-12 { v / m * 100.0 } else { 100.0 };
    key(&mut l, "transform/position", poses, |p| KV::Vec3(arr(p.eye)));
    key(&mut l, "transform/orientation", poses, |p| KV::Vec3(p.orientation()));
    key(&mut l, "transform/scale", poses, |p| KV::Vec3([pct(p.scale.x, most.x), pct(p.scale.y, most.y), pct(p.scale.z, most.z)]));
    l
}

/// The nodes `want` makes layers from. For nulls: the objects, without cameras, lights and the
/// bones of a skeleton.
fn subjects(m: &Model, want: Want) -> Vec<(usize, Subject)> {
    let bones: HashSet<usize> = m.skins.iter().flat_map(|s| s.joints.iter().copied()).collect();
    m.nodes
        .iter()
        .enumerate()
        .filter_map(|(i, n)| {
            let subject = match want {
                Want::Cameras => Subject::Camera(m.cameras.get(n.camera?)?.clone()),
                Want::Lights => Subject::Light(m.lights.get(n.light?)?.clone()),
                Want::Nulls if n.camera.is_some() || n.light.is_some() || bones.contains(&i) => return None,
                Want::Nulls => Subject::Null(if n.name.is_empty() { format!("Object {}", i + 1) } else { n.name.clone() }),
            };
            Some((i, subject))
        })
        .collect()
}

fn too_many(cmd: &str) -> EngineError {
    bad(cmd, format!("too long to key on every frame (more than {MAX_POSES} positions): trim the model layer first"))
}

fn create(s: &mut Session, p: &Value, want: Want) -> Result<Value> {
    let (cmd, label) = match want {
        Want::Cameras => ("camera.fromModel", "Create Cameras from 3D Model"),
        Want::Lights => ("light.fromModel", "Create Lights from 3D Model"),
        Want::Nulls => ("layer.nullsFromModel", "Create Nulls from 3D Model"),
    };
    let still = b_p(p, "still").unwrap_or(false);
    let cid = comp_id(s, p)?;
    let comp = s.project.comp(cid).ok_or(EngineError::NoComp)?.clone();
    let ids = model_layers(s, p, &comp, cmd)?;
    let env = Env::of(s, cid);
    let ctx = env.ctx(&s.project, cid, &comp);
    let mut found: Vec<(Subject, Vec<Pose>)> = vec![];
    let mut count = 0usize;
    for id in &ids {
        let l = comp.layer(*id).ok_or(EngineError::NoComp)?;
        let LayerSource::Model { item } = l.source else { continue };
        let Some(ItemKind::Footage(f)) = s.project.item(item).map(|i| &i.kind) else { continue };
        let Some(m) = s.footage.model(item, f) else { return Err(bad(cmd, format!("can't read the model of `{}`", l.name))) };
        let frames = frames(&comp, l);
        // Whether to key on each frame is known only below; more frames than this never are.
        let too_long = usize::try_from(frames.end - frames.start).is_ok_and(|n| n > MAX_POSES);
        let moving_layer = layer_moves(&comp, l);
        let subjects = subjects(&m, want);
        // The clip playing on each frame: one, unless Animation is keyed to change.
        let times: Vec<Tick> = if too_long { vec![] } else { frames.map(|f| comp.frame_rate.tick_of(f)).collect() };
        let playing = |t: Tick| ModelClock::of(&ctx.at(t), l).clip;
        let switches = l.props.prop("geometryOptions/animation").is_some_and(|p| p.is_animated() || p.has_expression());
        if too_long && switches && !subjects.is_empty() {
            return Err(too_many(cmd));
        }
        let mut clips = vec![playing(ctx.time)];
        if switches {
            clips.extend(times.iter().map(|t| playing(*t)));
            clips.sort_unstable();
            clips.dedup();
        }
        let motions: Vec<(Option<usize>, HashMap<usize, NodeMotion>)> =
            clips.into_iter().map(|c| (c, m.node_motion(subjects.iter().map(|(n, _)| *n), c).into_iter().collect())).collect();
        for (node, subject) in &subjects {
            let of_node: Vec<(Option<usize>, &NodeMotion)> = motions.iter().filter_map(|(c, all)| Some((*c, all.get(node)?))).collect();
            let at = |t: Tick| {
                let clip = playing(t);
                let motion = of_node.iter().find(|(c, _)| *c == clip).or(of_node.first())?.1;
                let (w, laps) = place(&ctx.at(t), l, &m, motion);
                Some((w, (clip, laps)))
            };
            let animated = switches || of_node.iter().any(|(_, motion)| motion.clips().next().is_some());
            if want == Want::Nulls && !animated && !moving_layer && !still {
                continue;
            }
            let mut poses = vec![];
            if (animated || moving_layer) && (too_long || !times.is_empty()) {
                count = count.saturating_add(times.len());
                if too_long || count > MAX_POSES {
                    return Err(too_many(cmd));
                }
                let mut before = None;
                for t in &times {
                    let Some((w, now)) = at(*t) else { continue };
                    let cut = before.as_ref().is_some_and(|b| *b != now);
                    before = Some(now);
                    poses.push(Pose::new(*t, w, cut));
                }
            } else if let Some((w, _)) = at(ctx.time) {
                poses.push(Pose::new(ctx.time, w, false));
            }
            poses.retain(Pose::finite);
            if !poses.is_empty() {
                found.push((subject.clone(), poses));
            }
        }
    }
    if found.is_empty() {
        return Err(bad(
            cmd,
            match want {
                Want::Cameras => "the model has no cameras",
                Want::Lights => "the model has no lights (KHR_lights_punctual)",
                Want::Nulls if still => "the model has no objects",
                Want::Nulls => "nothing in the model moves",
            },
        ));
    }
    let made = s.edit(label, None, |proj, st| {
        let mut made = vec![];
        for (subject, poses) in &found {
            let c = proj.comp(cid).cloned().ok_or(EngineError::NoComp)?;
            let l = match subject {
                Subject::Camera(mc) => camera_layer(proj, &c, mc, poses),
                Subject::Light(light) => light_layer(proj, &c, light, poses),
                Subject::Null(name) => null_layer(proj, &c, name, poses),
            };
            made.push(insert_layer(proj, st, cid, l)?.0);
        }
        Ok(made)
    })?;
    // What a 3D file has no place for, so that nobody takes it for complete.
    let warnings: Vec<&str> = match want {
        Want::Cameras => vec!["changes of the lens are not imported: if a camera zooms in the 3D scene, key cameraOptions/zoom"],
        Want::Lights => vec!["changes of a light itself are not imported: if its brightness, colour or cone changes in the 3D scene, key its lightOptions"],
        Want::Nulls => vec![],
    };
    if let Some(w) = warnings.first() {
        s.toast(format!("{label}: {w}"));
    }
    Ok(json!({"layers": made, "warnings": warnings}))
}

pub(super) fn cameras(s: &mut Session, p: &Value) -> Result<Value> {
    create(s, p, Want::Cameras)
}

pub(super) fn lights(s: &mut Session, p: &Value) -> Result<Value> {
    create(s, p, Want::Lights)
}

pub(super) fn nulls(s: &mut Session, p: &Value) -> Result<Value> {
    create(s, p, Want::Nulls)
}
