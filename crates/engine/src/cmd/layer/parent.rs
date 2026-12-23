use effectcraft_geom::{Mat3, Mat4, Vec2, Vec3, vec2};
use effectcraft_keyframe::{Ease, Keyframe, spatial_segment_length};
use effectcraft_project::Property;

use super::{Comp, EngineError, ItemId, KV, Layer, LayerId, PropGroup, Result, Session, Tick, Value, b_p, bad, layers_p, resolve_layer, unlocked};

/// Re-express a layer in its new parent space without moving its anchor.
pub(crate) struct ParentFix {
    pub layer: LayerId,
    /// Maps Position, and a camera's or light's Point of Interest, from the old parent's space
    /// into the new one's. It leaves the depth of a 2D layer alone.
    m: Mat4,
    /// Rotation or Orientation, and Scale, where they can follow the relative parent transform.
    pose: Option<Pose>,
}

/// A relative parent transform, as it applies to a layer's own turn and size.
#[derive(Clone, Copy)]
struct Pose {
    turn: Turn,
    /// Multiplied into Scale, axis by axis (some or all negative for a mirrored parent).
    scale: [f64; 3],
    /// Added to Position, so that the layer's plane stays where it is and not its anchor point.
    shift: Vec3,
}

#[derive(Clone, Copy)]
enum Turn {
    /// A 2D layer: `Rotation' = sign * Rotation + offset`.
    Rotation { sign: f64, offset: f64 },
    /// A 3D layer: `Orientation' = correction * Orientation`.
    Orientation(Mat4),
    /// A 3D layer whose Orientation is replaced by Auto-Orient.
    AutoOrient,
}

impl ParentFix {
    /// Re-express the layer's Position, its turn and its Scale (every key) in the new parent's space.
    pub fn apply(&self, l: &mut Layer) {
        let Some(tr) = l.props.sub_mut("transform") else { return };
        map_separate_position(self.m, tr);
        for name in ["position", "poi"] {
            if let Some(pr) = tr.get_mut(name) {
                map_path(self.m, pr);
            }
        }
        let Some(Pose { turn, scale, .. }) = self.pose else { return };
        match turn {
            Turn::Rotation { sign, offset } => {
                if let Some(pr) = tr.get_mut("rotation") {
                    let turned = |value: &KV| KV::Scalar(sign * value.as_f64() + offset);
                    pr.value = turned(&pr.value);
                    for key in &mut pr.keys {
                        key.value = turned(&key.value);
                        for ease in key.in_ease.iter_mut().chain(&mut key.out_ease) {
                            ease.speed *= sign;
                        }
                    }
                }
            }
            Turn::Orientation(correction) => {
                if let Some(pr) = tr.get_mut("orientation") {
                    reexpress_orientation(correction, pr);
                }
            }
            Turn::AutoOrient => {}
        }
        if let Some(pr) = tr.get_mut("scale") {
            let scaled = |value: &KV| {
                let v = value.as_vec3();
                KV::Vec3(std::array::from_fn(|i| v[i] * scale[i]))
            };
            // The depth of a 2D layer has a Scale too, which nothing shows.
            let axes = if matches!(turn, Turn::Rotation { .. }) { 2 } else { 3 };
            let alike = scale.iter().take(axes).all(|factor| (factor - scale[0]).abs() <= 1e-9 * scale[0].abs());
            pr.value = scaled(&pr.value);
            for key in &mut pr.keys {
                key.value = scaled(&key.value);
                // Scale's temporal speeds use the same units as its values. One ease can stand
                // for all axes, as long as they share a speed.
                for side in [&mut key.in_ease, &mut key.out_ease] {
                    if let [shared] = side[..]
                        && !alike
                    {
                        *side = vec![shared; 3];
                    }
                    for (ease, factor) in side.iter_mut().zip(scale) {
                        multiply_speed(ease, factor);
                    }
                }
            }
        }
    }
}

/// Multiply a speed, as long as the result is still a number.
fn multiply_speed(ease: &mut Ease, factor: f64) {
    let speed = ease.speed * factor;
    if speed.is_finite() {
        ease.speed = speed;
    }
}

/// Map a property of points by `m`, with the handles of its path and the speeds along it.
fn map_path(m: Mat4, pr: &mut Property) {
    let point = |value: &KV| {
        let q = m.apply(Vec3::from(value.as_vec3()));
        KV::Vec3([q.x, q.y, q.z])
    };
    // Muted keys are no part of the path.
    let lengths = |keys: &[Keyframe]| -> Vec<f64> {
        let keys: Vec<Keyframe> = keys.iter().filter(|key| !key.muted).cloned().collect();
        (1..keys.len()).map(|i| spatial_segment_length(&keys, i - 1)).collect()
    };
    let before = lengths(&pr.keys);
    pr.value = point(&pr.value);
    for key in &mut pr.keys {
        key.value = point(&key.value);
        // Handles are vectors, so the parent's translation is excluded.
        for handle in [&mut key.spatial_in, &mut key.spatial_out] {
            let v = m.apply_vec(Vec3::from(*handle));
            *handle = [v.x, v.y, v.z];
        }
    }
    if !pr.spatial {
        return;
    }
    // A speed is the distance covered along the path in a second. Where the parent doesn't scale
    // all axes alike, it follows the length of the path on its side of the key; at both ends of
    // the path only the other side has one.
    let uniform = uniform_rotation(m).map(|(_, factor)| factor.abs());
    let ratios: Vec<f64> = lengths(&pr.keys).iter().zip(before).map(|(after, before)| after / before).collect();
    let mut passed = 0usize;
    for key in &mut pr.keys {
        let (earlier, later) = (passed.checked_sub(1).and_then(|i| ratios.get(i)), ratios.get(passed));
        for (side, ratio) in [(&mut key.in_ease, earlier.or(later)), (&mut key.out_ease, later.or(earlier))] {
            for ease in side {
                multiply_speed(ease, uniform.or(ratio.copied()).unwrap_or(1.0));
            }
        }
        passed += usize::from(!key.muted);
    }
}

/// Map separate X, Y and Z Position by `m`. A key takes the other axes as they are at its time.
fn map_separate_position(m: Mat4, tr: &mut PropGroup) {
    let names = ["positionX", "positionY", "positionZ"];
    // Read all axes before writing any of them.
    let axes = names.map(|name| tr.get(name).cloned());
    if axes[0].is_none() {
        return;
    }
    let mapped = |axis: usize, p: [f64; 3]| {
        let q = m.apply(Vec3::from(p));
        KV::Scalar([q.x, q.y, q.z][axis])
    };
    let at = |t: Tick| axes.each_ref().map(|axis| axis.as_ref().map_or(0.0, |axis| axis.value_at(t).as_f64()));
    let now = axes.each_ref().map(|axis| axis.as_ref().map_or(0.0, |axis| axis.value.as_f64()));
    for (i, name) in names.into_iter().enumerate() {
        let Some(pr) = tr.get_mut(name) else { continue };
        pr.value = mapped(i, now);
        // Under a parent that isn't turned, each axis follows itself alone, and so do its speeds.
        let own = m.0[i][i];
        let alone = (0..3).all(|j| j == i || m.0[i][j].abs() <= 1e-9 * own.abs());
        for key in &mut pr.keys {
            let mut p = at(key.time);
            // A muted key has a value of its own, which the axis doesn't take.
            p[i] = key.value.as_f64();
            key.value = mapped(i, p);
            for ease in key.in_ease.iter_mut().chain(&mut key.out_ease).filter(|_| alone) {
                multiply_speed(ease, own);
            }
        }
    }
}

/// Where `m` takes the three axes.
fn axes(m: Mat4) -> [Vec3; 3] {
    [Vec3::from([1.0, 0.0, 0.0]), Vec3::from([0.0, 1.0, 0.0]), Vec3::from([0.0, 0.0, 1.0])].map(|axis| m.apply_vec(axis))
}

/// The rotation and signed scale factor of a uniform parent transform's linear part (negative for a
/// mirrored parent). `None` for a non-uniform or degenerate transform.
fn uniform_rotation(m: effectcraft_geom::Mat4) -> Option<(effectcraft_geom::Mat4, f64)> {
    use effectcraft_geom::{Mat4, vec3};
    let a = m.0;
    let columns = [vec3(a[0][0], a[1][0], a[2][0]), vec3(a[0][1], a[1][1], a[2][1]), vec3(a[0][2], a[1][2], a[2][2])];
    let magnitude = columns[0].x.hypot(columns[0].y).hypot(columns[0].z);
    if !magnitude.is_finite() || magnitude <= 0.0 {
        return None;
    }
    let c = columns.map(|c| c / magnitude);
    if c.iter().any(|c| (c.dot(*c) - 1.0).abs() > 1e-9) || c[0].dot(c[1]).abs() > 1e-9 || c[0].dot(c[2]).abs() > 1e-9 || c[1].dot(c[2]).abs() > 1e-9 {
        return None;
    }
    let cross = vec3(c[1].y * c[2].z - c[1].z * c[2].y, c[1].z * c[2].x - c[1].x * c[2].z, c[1].x * c[2].y - c[1].y * c[2].x);
    let factor = if c[0].dot(cross) < 0.0 { -magnitude } else { magnitude };
    let mut rotation = Mat4::IDENTITY;
    for row in 0..3 {
        for col in 0..3 {
            rotation.0[row][col] = a[row][col] / factor;
        }
    }
    Some((rotation, factor))
}

/// The equivalent XYZ Euler triple nearest `reference`: each axis moved by whole turns, or the
/// `(x + 180, 180 - y, z + 180)` form when that is nearer.
fn nearest_euler(euler: [f64; 3], reference: [f64; 3]) -> [f64; 3] {
    let near = |v: [f64; 3]| -> [f64; 3] { std::array::from_fn(|i| v[i] + ((reference[i] - v[i]) / 360.0).round() * 360.0) };
    let natural = near(euler);
    let flipped = near([euler[0] + 180.0, 180.0 - euler[1], euler[2] + 180.0]);
    let distance = |v: [f64; 3]| v.iter().zip(reference.iter()).map(|(a, b)| (a - b).powi(2)).sum::<f64>();
    if distance(flipped) < distance(natural) { flipped } else { natural }
}

/// The Euler Orientation of `correction * Orientation(o)`, in the form nearest `reference`.
fn reexpress_euler(correction: effectcraft_geom::Mat4, o: [f64; 3], reference: [f64; 3]) -> [f64; 3] {
    let world = correction * effectcraft_geom::Mat4::orientation(effectcraft_geom::Vec3::from(o));
    let angles = world.orientation_angles();
    nearest_euler([angles.x, angles.y, angles.z], reference)
}

/// Re-express Orientation as `correction * Orientation`, retaining authored keys and easing.
/// Orientation interpolates along quaternion arcs: a constant left rotation preserves those arcs
/// and their angular speeds, so converting the endpoints preserves the entire eased animation.
fn reexpress_orientation(correction: effectcraft_geom::Mat4, pr: &mut effectcraft_project::Property) {
    if (0..3).all(|row| (0..3).all(|col| (correction.0[row][col] - if row == col { 1.0 } else { 0.0 }).abs() < 1e-12)) {
        return;
    }
    let value = pr.value.as_vec3();
    pr.value = KV::Vec3(reexpress_euler(correction, value, value));
    let mut prev: Option<([f64; 3], [f64; 3])> = None;
    for key in &mut pr.keys {
        let o = key.value.as_vec3();
        let reference = match prev {
            Some((before, after)) => [after[0] + o[0] - before[0], after[1] + o[1] - before[1], after[2] + o[2] - before[2]],
            None => o,
        };
        let n = reexpress_euler(correction, o, reference);
        key.value = KV::Vec3(n);
        prev = Some((o, n));
    }
}

/// Correction for the Orientation of a camera or light whose Orientation and X/Y/Z Rotation are
/// `turned`: its forward and up directions come out where `m` takes them. That works for every
/// parent transform, as these have no Scale or shape that could be skewed. A two-node rig is also
/// turned towards its Point of Interest, `aim` away from it. `None` for a degenerate direction.
fn view_correction(m: effectcraft_geom::Mat4, aim: Option<effectcraft_geom::Vec3>, turned: effectcraft_geom::Mat4) -> Option<effectcraft_geom::Mat4> {
    use effectcraft_geom::{Mat4, vec3};
    use effectcraft_render::three_d::camera::basis_rotation;
    let up = vec3(0.0, 1.0, 0.0);
    let towards = |aim: effectcraft_geom::Vec3| (aim.length() > 1e-9 && aim.length().is_finite()).then(|| basis_rotation(aim, up));
    let (before, after) = match aim {
        Some(aim) => (towards(aim)?, towards(m.apply_vec(aim))?),
        None => (Mat4::IDENTITY, Mat4::IDENTITY),
    };
    let view = m * before * turned;
    let (forward, down) = (view.apply_vec(vec3(0.0, 0.0, 1.0)).normalize(), view.apply_vec(up).normalize());
    (forward.cross(down).length() > 1e-9).then(|| after.transpose() * basis_rotation(forward, down) * turned.transpose())
}

/// The correction of Orientation and the factors of Scale that keep a layer turned by `turned`
/// where `m` takes it. Exact for its own plane, which lies `off` in front of the anchor point.
/// `None` when `m` skews the plane, as a parent scaled more along one axis does to a layer turned
/// against it: no Scale can say that.
fn plane_pose(m: Mat4, turned: Mat4, off: f64) -> Option<Pose> {
    let [x, y, z] = axes(m * turned);
    let (width, height) = (x.length(), y.length());
    if width <= 0.0 || height <= 0.0 || x.dot(y).abs() > 1e-9 * width * height {
        return None;
    }
    let (x, y) = (x / width, y / height);
    let front = x.cross(y);
    let depth = z.dot(front);
    let axes = Mat4([[x.x, y.x, front.x, 0.0], [x.y, y.y, front.y, 0.0], [x.z, y.z, front.z, 0.0], [0.0, 0.0, 0.0, 1.0]]);
    // The way from the anchor point to the plane can come out leaning, which Scale can't say.
    Some(Pose { turn: Turn::Orientation(axes * turned.transpose()), scale: [width, height, depth], shift: (z - front * depth) * off })
}

/// How the Orientation and Scale of a 3D layer follow the relative parent transform `m`. `None`
/// leaves both as authored.
fn pose_3d(ectx: &effectcraft_render::EvalCtx, layer: &Layer, m: Mat4) -> Option<Pose> {
    use effectcraft_render::three_d::camera::{auto_orient_3d, is_two_node, layer_rotation};
    let tr = layer.transform()?;
    let orientation = tr.get("orientation")?;
    // Cameras and lights have no Scale; their Orientation is re-expressed alone.
    let scale = tr.get("scale");
    // Expression-driven values stay authored. Auto-orient replaces Orientation, except
    // a two-node rig, whose roll is re-expressed against its new aim.
    let rig = layer.is_camera() || layer.is_light();
    let two_node = rig && is_two_node(layer);
    if orientation.expr.is_some()
        || scale.is_some_and(|scale| scale.expr.is_some())
        || (rig && layer.auto_orient != effectcraft_project::AutoOrient::Off && !two_node)
    {
        return None;
    }
    let turned = layer_rotation(ectx, layer);
    let position = Vec3::from(ectx.v3(layer, tr, "position", [ectx.comp.width as f64 / 2.0, ectx.comp.height as f64 / 2.0, -1000.0]));
    let pose = if rig {
        let aim = two_node.then(|| Vec3::from(ectx.v3(layer, tr, "poi", [ectx.comp.width as f64 / 2.0, ectx.comp.height as f64 / 2.0, 0.0])) - position);
        Pose { turn: Turn::Orientation(view_correction(m, aim, turned)?), scale: [1.0; 3], shift: Vec3::ZERO }
    } else if let Some(facing) = auto_orient_3d(ectx, layer, position) {
        // The layer turns by itself, so only its size is left to follow.
        let [x, y, z] = ["rotationX", "rotationY", "rotation"].map(|name| ectx.f(layer, tr, name, 0.0));
        Pose { turn: Turn::AutoOrient, scale: axes(m * facing * Mat4::rotation_xyz(x, y, z)).map(Vec3::length), shift: Vec3::ZERO }
    } else if let Some((correction, factor)) = uniform_rotation(m) {
        Pose { turn: Turn::Orientation(correction), scale: [factor; 3], shift: Vec3::ZERO }
    } else {
        let [anchor, scale] = [("anchor", 0.0), ("scale", 100.0)].map(|(name, default)| ectx.v3(layer, tr, name, [default; 3])[2]);
        plane_pose(m, turned, -anchor * scale / 100.0)?
    };
    let finite = |pr: &Property, factors: [f64; 3]| {
        let mut values = std::iter::once(&pr.value).chain(pr.keys.iter().map(|key| &key.value));
        values.all(|value| value.as_vec3().iter().zip(factors).all(|(v, factor)| (v * factor).is_finite()))
    };
    let correction_finite = !matches!(pose.turn, Turn::Orientation(m) if m.0.iter().flatten().any(|v| !v.is_finite()));
    let usable = correction_finite && pose.shift.length().is_finite() && finite(orientation, [1.0; 3]) && scale.is_none_or(|scale| finite(scale, pose.scale));
    usable.then_some(pose)
}

/// How the Rotation and Scale of a 2D layer follow the change `m` from the parent transform `old`
/// to `new`.
fn pose_2d(ectx: &effectcraft_render::EvalCtx, layer: &Layer, old: &Mat3, new: &Mat3, m: &Mat3) -> Pose {
    // The direction and length that `m` gives to a line at `degrees`.
    let along = |degrees: f64| {
        let (sin, cos) = degrees.to_radians().sin_cos();
        m.apply_vec(vec2(cos, sin))
    };
    let angle = |v: Vec2| v.y.atan2(v.x).to_degrees();
    // The direction of its path turns with the parent already.
    let heading = effectcraft_render::three_d::camera::path_heading(ectx, layer);
    let rotation = layer.transform().map_or(0.0, |tr| ectx.f(layer, tr, "rotation", 0.0));
    let turned = rotation + heading.unwrap_or(0.0);
    let (x, y) = (along(turned), along(turned + 90.0));
    let (width, height) = (x.length(), y.length());
    // A mirrored parent turns its children the other way.
    let sign = if m.determinant() < 0.0 { -1.0 } else { 1.0 };
    if width > 0.0 && height > 0.0 && x.dot(y).abs() <= 1e-9 * width * height {
        let offset = angle(x) - heading.map_or(0.0, |heading| angle(along(heading))) - sign * rotation;
        let offset = offset - 360.0 * (offset / 360.0).round();
        return Pose { turn: Turn::Rotation { sign, offset }, scale: [width, sign * height, 1.0], shift: Vec3::ZERO };
    }
    // A parent of other proportions skews a layer turned against it, which no Rotation and Scale
    // can say. Those of the two parents count one by one. One with a Scale of 0 passes that on.
    let decompose = |m: &Mat3| {
        let (x, area) = (m.apply_vec(vec2(1.0, 0.0)), m.determinant());
        let width = x.length();
        (angle(x), width, if width > 1e-12 { area / width } else { 0.0 })
    };
    let ((turn_old, width_old, height_old), (turn_new, width_new, height_new)) = (decompose(old), decompose(new));
    let offset = if heading.is_some() { 0.0 } else { height_new.signum() * (turn_old - turn_new) };
    Pose { turn: Turn::Rotation { sign, offset }, scale: [width_old / width_new, height_old / height_new, 1.0], shift: Vec3::ZERO }
}

/// A parent change retains 2D transforms and the world-space anchor of 3D layers (Position,
/// and Point of Interest for two-node cameras and lights). Position is
/// re-expressed in the new parent's space (`None`: the composition), evaluated at the current
/// time.
pub(crate) fn parent_fixes(s: &Session, cid: ItemId, ids: &[LayerId], parent: Option<LayerId>) -> Vec<ParentFix> {
    let Some(comp) = s.project.comp(cid) else { return vec![] };
    let ectx = effectcraft_render::EvalCtx {
        project: &s.project,
        comp_id: cid,
        comp,
        time: s.time(),
        expr: s.expr.as_deref(),
        footage: Some(s.footage.as_ref()),
        property_overrides: &[],
        media_overrides: &[],
        reads: None,
    };
    let space_3d = |id: Option<LayerId>| {
        id.and_then(|id| comp.layer(id)).map_or(effectcraft_geom::Mat4::IDENTITY, |layer| {
            // Parent transforms do not inherit the parent's source pixel-aspect stretch. Cameras
            // and lights have no source, and none.
            let world = ectx.world_matrix(layer);
            let par = if layer.is_camera() || layer.is_light() { 1.0 } else { ectx.par_ratio(layer) };
            let a = layer.transform().map(|tr| ectx.v3(layer, tr, "anchor", [0.0; 3])).unwrap_or([0.0; 3]);
            let anchor = effectcraft_geom::vec3(a[0], a[1], if layer.is_3d() { a[2] } else { 0.0 });
            world
                * effectcraft_geom::Mat4::translate(anchor)
                * effectcraft_geom::Mat4::scale(effectcraft_geom::vec3(1.0 / par, 1.0, 1.0))
                * effectcraft_geom::Mat4::translate(-anchor)
        })
    };
    // A 2D layer is drawn with the x and y of its parent's transform, whether that is 2D or 3D.
    // A parent seen edge-on has none to give: the layer can't be seen under it, wherever it is.
    let space = |id: Option<LayerId>| {
        let m = space_3d(id).plane_to_mat3();
        let a = m.0;
        let size = a[0][0].hypot(a[0][1]).hypot(a[1][0]).hypot(a[1][1]);
        (m, m.determinant().abs() > 1e-9 * size * size)
    };
    let mut fixes = vec![];
    let (new_m, usable) = space(parent);
    if let Some(inv) = new_m.inverse().filter(|_| usable) {
        for l in comp.layers.iter().filter(|l| ids.contains(&l.id) && !l.is_3d() && l.parent != parent) {
            let (old_m, usable) = space(l.parent);
            // Coming from a 2D parent with a Scale of 0, the layer stays as hidden as it was.
            if !usable && l.parent.and_then(|id| comp.layer(id)).is_some_and(Layer::is_3d) {
                continue;
            }
            let m = inv * old_m;
            fixes.push(ParentFix { layer: l.id, m: Mat4::from_mat3_affine(&m), pose: Some(pose_2d(&ectx, l, &old_m, &new_m, &m)) });
        }
    }
    if let Some(inv) = space_3d(parent).inverse().filter(|m| m.0.iter().flatten().all(|v| v.is_finite())) {
        for layer in comp.layers.iter().filter(|l| ids.contains(&l.id) && l.is_3d() && l.parent != parent) {
            let m = inv * space_3d(layer.parent);
            // A one-node camera or light has no Scale to carry a mirror, and its frame (forward and
            // down) would come out reversed: compensate none of it, so Position and Orientation stay
            // as authored instead of half-following the parent.
            let rig = layer.is_camera() || layer.is_light();
            let [x, y, z] = axes(m);
            if rig && !effectcraft_render::three_d::camera::is_two_node(layer) && x.cross(y).dot(z) < 0.0 {
                continue;
            }
            if m.0.iter().flatten().all(|v| v.is_finite()) {
                let pose = pose_3d(&ectx, layer, m);
                let m = pose.map_or(m, |pose| Mat4::translate(pose.shift) * m);
                fixes.push(ParentFix { layer: layer.id, m, pose });
            }
        }
    }
    fixes
}

/// Validate the proposed ancestor chain before any authored edit, including when compensation
/// is disabled. Bound both unique ancestors and linear lookup/selection work on loaded graphs.
fn check_parent_chain(comp: &Comp, ids: &[LayerId], parent: Option<LayerId>, max_visits: usize, max_work: usize) -> Result<()> {
    let mut seen = std::collections::HashSet::new();
    let mut work = 0usize;
    let mut cur = parent;
    while let Some(id) = cur {
        if seen.len() >= max_visits {
            return Err(bad("layer.setParent", "parent chain exceeds the safety visit limit"));
        }
        if !seen.insert(id) {
            return Err(bad("layer.setParent", "parent chain contains an existing cycle"));
        }
        for selected in ids {
            if work >= max_work {
                return Err(bad("layer.setParent", "parent chain exceeds the safety work limit"));
            }
            work += 1;
            if *selected == id {
                return Err(bad("layer.setParent", "parenting would create a cycle"));
            }
        }
        let mut ancestor = None;
        for layer in &comp.layers {
            if work >= max_work {
                return Err(bad("layer.setParent", "parent chain exceeds the safety work limit"));
            }
            work += 1;
            if layer.id == id {
                ancestor = Some(layer);
                break;
            }
        }
        let layer = ancestor.ok_or_else(|| bad("layer.setParent", "parent chain refers to a missing layer"))?;
        cur = layer.parent;
    }
    Ok(())
}

pub(super) fn set_parent(s: &mut Session, p: &Value) -> Result<Value> {
    let (cid, ids) = layers_p(s, p)?;
    // Locked layers keep their parent (several at once: the others are parented).
    let ids = unlocked(s, cid, ids, "layer.setParent")?;
    let comp = s.project.comp(cid).ok_or(EngineError::NoComp)?;
    let parent = match p.get("parent") {
        None | Some(Value::Null) => None,
        Some(v) => Some(resolve_layer(comp, v).ok_or_else(|| bad("layer.setParent", "no such parent layer"))?),
    };
    // A loaded cycle need not include a selected child. Validate before compensation or edit;
    // do not impose the renderer's 64-ancestor truncation as a new ordinary hierarchy limit.
    check_parent_chain(comp, &ids, parent, 4096, 1_048_576)?;
    // Like AE's pick-whip, parenting keeps the layer where it is: its transform is re-expressed
    // in the new parent's space (Position, Rotation, Scale), unless `compensate: false`.
    let compensate = b_p(p, "compensate").unwrap_or(true);
    let fixes = if compensate { parent_fixes(s, cid, &ids, parent) } else { vec![] };
    s.edit("Parent", None, |proj, _| {
        let comp = proj.comp_mut(cid).ok_or(EngineError::NoComp)?;
        for l in comp.layers.iter_mut_where(|l| ids.contains(&l.id)) {
            l.parent = parent;
            if let Some(f) = fixes.iter().find(|f| f.layer == l.id) {
                f.apply(l);
            }
        }
        Ok(())
    })?;
    Ok(Value::Null)
}

#[cfg(test)]
mod parent_chain_tests {
    use super::super::json;
    use super::*;
    use std::sync::Arc;

    fn fixture() -> (Session, u64, u64, u64) {
        let mut s = Session::default();
        s.execute("comp.new", json!({"name":"Parent safety","width":16,"height":16,"duration":1})).unwrap();
        let a = s.execute("layer.newSolid", json!({"name":"A"})).unwrap()["layer"].as_u64().unwrap();
        let b = s.execute("layer.newSolid", json!({"name":"B"})).unwrap()["layer"].as_u64().unwrap();
        let c = s.execute("layer.newSolid", json!({"name":"C"})).unwrap()["layer"].as_u64().unwrap();
        for id in [a, b, c] {
            s.execute("prop.set", json!({"layer":id,"path":"transform/anchor","value":[0,0,0]})).unwrap();
        }
        s.execute("prop.set", json!({"layer":a,"path":"transform/position","value":[100,200,0]})).unwrap();
        s.execute("prop.set", json!({"layer":c,"path":"transform/position","value":[10,20,0]})).unwrap();
        s.history.undo.clear();
        (s, a, b, c)
    }
    fn malformed_parent(s: &mut Session, child: u64, parent: u64) {
        let cid = s.active_comp_id().unwrap();
        Arc::make_mut(&mut s.project).comp_mut(cid).unwrap().layer_mut(LayerId(child)).unwrap().parent = Some(LayerId(parent));
    }
    fn assert_atomic_error(s: &mut Session, child: u64, parent: u64, compensate: bool, message: &str) {
        let before = s.project.clone();
        let revision = s.revision;
        let undo = s.history.undo.len();
        let err = s.execute("layer.setParent", json!({"layers":[child],"parent":parent,"compensate":compensate})).unwrap_err();
        assert!(err.to_string().contains(message), "{err}");
        assert!(Arc::ptr_eq(&before, &s.project));
        assert_eq!(s.revision, revision);
        assert_eq!(s.history.undo.len(), undo);
    }
    #[test]
    fn loaded_cycle_excluding_selected_child_is_rejected_atomically() {
        for compensate in [true, false] {
            let (mut s, a, b, c) = fixture();
            // Simulate a malformed loaded project. Never execute this on the unguarded baseline.
            malformed_parent(&mut s, a, b);
            malformed_parent(&mut s, b, a);
            assert_atomic_error(&mut s, c, a, compensate, "existing cycle");
        }
    }
    #[test]
    fn dangling_loaded_parent_is_rejected_atomically() {
        for compensate in [true, false] {
            let (mut s, a, _, c) = fixture();
            malformed_parent(&mut s, a, u64::MAX);
            assert_atomic_error(&mut s, c, a, compensate, "missing layer");
        }
    }
    #[test]
    fn selected_descendant_and_direct_self_are_rejected() {
        let (mut s, a, _, c) = fixture();
        assert_atomic_error(&mut s, c, c, false, "create a cycle");
        s.execute("layer.setParent", json!({"layers":[a],"parent":c,"compensate":false})).unwrap();
        assert_atomic_error(&mut s, c, a, true, "create a cycle");
    }
    #[test]
    fn ordinary_parent_and_unparent_keep_explicit_false_and_undo_semantics() {
        for compensate in [true, false] {
            let (mut s, a, _, c) = fixture();
            let old = s.project.clone();
            let world = |s: &Session| {
                let cid = s.active_comp_id().unwrap();
                let comp = s.active_comp().unwrap();
                let ctx = effectcraft_render::EvalCtx::new(&s.project, cid, comp, s.time());
                ctx.world_matrix(comp.layer(LayerId(c)).unwrap()).apply(effectcraft_geom::Vec3::ZERO)
            };
            let before = world(&s);
            s.execute("layer.setParent", json!({"layers":[c],"parent":a,"compensate":compensate})).unwrap();
            let expected = if compensate { before } else { before + effectcraft_geom::vec3(100.0, 200.0, 0.0) };
            assert!((world(&s) - expected).length() < 1e-9);
            assert_eq!(s.active_comp().unwrap().layer(LayerId(c)).unwrap().parent, Some(LayerId(a)));
            assert_eq!(s.history.undo.len(), 1);
            let parented = s.project.clone();
            assert!(s.undo());
            assert!(Arc::ptr_eq(&s.project, &old));
            assert!(s.redo());
            assert!(Arc::ptr_eq(&s.project, &parented));
            s.execute("layer.setParent", json!({"layers":[c],"parent":null,"compensate":compensate})).unwrap();
            assert_eq!(s.active_comp().unwrap().layer(LayerId(c)).unwrap().parent, None);
            assert!(s.undo());
            assert!(Arc::ptr_eq(&s.project, &parented));
        }
    }
    #[test]
    fn ancestor_and_lookup_work_budgets_fail_closed() {
        let (mut s, a, b, c) = fixture();
        malformed_parent(&mut s, a, b);
        let comp = s.active_comp().unwrap();
        // New solids are inserted above the selection: C,B,A. Walking A->B scans
        // three then two layers, and compares the one selected child twice: seven work units.
        assert_eq!(comp.layers.iter().map(|l| l.id).collect::<Vec<_>>(), vec![LayerId(c), LayerId(b), LayerId(a)]);
        assert!(check_parent_chain(comp, &[LayerId(c)], Some(LayerId(a)), 2, 7).is_ok());
        assert!(check_parent_chain(comp, &[LayerId(c)], Some(LayerId(a)), 2, 6).unwrap_err().to_string().contains("work limit"));
        assert!(check_parent_chain(comp, &[LayerId(c)], Some(LayerId(a)), 2, 256).is_ok());
        assert!(check_parent_chain(comp, &[LayerId(c)], Some(LayerId(a)), 1, 256).unwrap_err().to_string().contains("visit limit"));
        assert!(check_parent_chain(comp, &[LayerId(c)], Some(LayerId(a)), 2, 1).unwrap_err().to_string().contains("work limit"));
        assert!(check_parent_chain(comp, &[LayerId(c)], None, 0, 0).is_ok(), "unparenting does not traverse ancestors");
    }

    #[test]
    fn well_formed_chain_beyond_renderer_depth_is_not_unnecessarily_rejected() {
        let (s, _, _, c) = fixture();
        let mut comp = s.active_comp().unwrap().clone();
        let template = comp.layers.first().unwrap().clone();
        for n in 0..80 {
            let mut layer = template.clone();
            layer.id = LayerId(10_000 + n);
            layer.parent = (n < 79).then_some(LayerId(10_001 + n));
            comp.layers.push(layer);
        }
        assert!(check_parent_chain(&comp, &[LayerId(c)], Some(LayerId(10_000)), 4096, 1_048_576).is_ok());
    }
}
