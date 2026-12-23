//! 3D: cameras (Layer ▸ New ▸ Camera, Camera Settings), lights (Layer ▸ New ▸ Light, Light
//! Settings), the viewer's 3D views (View ▸ Switch 3D View, Reset 3D View) and the camera tools
//! (Orbit, Pan, Dolly) acting on the current 3D view.

use effectcraft_geom::{Mat4, Vec3, vec3};
use effectcraft_keyframe::Value as KV;
use effectcraft_project::build;
use effectcraft_project::{AutoOrient, Comp, ItemId, Layer, LayerId, LayerSource, LightKind};
use effectcraft_render::EvalCtx;
use effectcraft_render::three_d::camera::{self, PRESETS, Rig, View3D, ViewCam, Views3D, orientation_for, zoom_for_focal};
use effectcraft_time::Tick;
use serde_json::{Value, json};

use super::layer::{color_p, insert_layer};
use super::model3d::{report_switch, use_advanced_3d};
use super::{CommandSpec, b_p, bad, comp_id, f_p, has_comp, layer_mut, layer_p, merge_p, str_p, time_p, uint_fit};
use crate::{EngineError, Result, Session, cmd, query};

fn v3_p(p: &Value, k: &str) -> Option<[f64; 3]> {
    let a = p.get(k)?.as_array()?;
    let g = |i: usize| a.get(i).and_then(Value::as_f64);
    Some([g(0)?, g(1)?, g(2).unwrap_or(0.0)])
}

/// Set a property at comp time `t` (adds a key when it is animated).
fn set_at(l: &mut Layer, path: &str, t: Tick, v: KV) {
    let lt = l.layer_time(t);
    if let Some(pr) = l.props.prop_mut(path) {
        pr.set_value_at(lt, v);
    }
}

fn get_at(l: &Layer, path: &str, t: Tick) -> Option<KV> {
    l.props.prop(path).map(|pr| pr.value_at(l.layer_time(t)))
}

// cameras

/// Parse a camera type: `oneNode`/`twoNode` (or "One-Node Camera"…). Some(true) = two-node.
fn two_node_p(p: &Value) -> Option<bool> {
    let t = str_p(p, "type")?.to_ascii_lowercase().replace(['-', ' ', '_'], "");
    if t.starts_with("one") {
        Some(false)
    } else if t.starts_with("two") {
        Some(true)
    } else {
        None
    }
}

/// Zoom from `zoom`, `preset` ("50mm"), `focalLength` (mm) or `angleOfView` (degrees).
fn zoom_p(p: &Value, comp_w: f64) -> Result<Option<f64>> {
    if let Some(z) = f_p(p, "zoom") {
        return Ok(Some(z.max(0.1)));
    }
    if let Some(pr) = p.get("preset") {
        let focal = match pr {
            Value::Number(n) => n.as_f64(),
            Value::String(s) => {
                let k = s.trim().to_ascii_lowercase();
                PRESETS.iter().find(|(n, _)| n.eq_ignore_ascii_case(&k)).map(|(_, f)| *f).or_else(|| k.trim_end_matches("mm").trim().parse().ok())
            }
            _ => None,
        }
        .ok_or_else(|| bad("layer.newCamera", format!("unknown preset {pr}; use one of 15mm, 20mm, 24mm, 28mm, 35mm, 50mm, 80mm, 135mm, 200mm")))?;
        return Ok(Some(zoom_for_focal(comp_w, focal)));
    }
    if let Some(f) = f_p(p, "focalLength") {
        return Ok(Some(zoom_for_focal(comp_w, f)));
    }
    if let Some(a) = f_p(p, "angleOfView") {
        return Ok(Some(comp_w * 0.5 / (a.clamp(0.1, 179.0).to_radians() * 0.5).tan()));
    }
    Ok(None)
}

/// Apply Camera Settings parameters to a camera layer at comp time `t`.
fn apply_camera(l: &mut Layer, comp: &Comp, p: &Value, t: Tick, cmd: &str) -> Result<()> {
    let w = comp.width as f64;
    if let Some(z) = zoom_p(p, w)? {
        set_at(l, "cameraOptions/zoom", t, KV::Scalar(z));
        // "Lock to Zoom" (default): the focus distance follows the zoom unless one is given.
        if b_p(p, "lockToZoom").unwrap_or(true) && f_p(p, "focusDistance").is_none() {
            set_at(l, "cameraOptions/focusDistance", t, KV::Scalar(z));
        }
    }
    if let Some(v) = b_p(p, "dof").or_else(|| b_p(p, "depthOfField")) {
        set_at(l, "cameraOptions/dof", t, KV::Bool(v));
    }
    for (k, path) in [("focusDistance", "cameraOptions/focusDistance"), ("aperture", "cameraOptions/aperture"), ("blurLevel", "cameraOptions/blurLevel")] {
        if let Some(v) = f_p(p, k) {
            set_at(l, path, t, KV::Scalar(v.max(0.0)));
        }
    }
    if let Some(fs) = f_p(p, "fStop") {
        // F-Stop = focal length / aperture, apertures in mm scaled like the presets (25.3 mm at 1920 px).
        let z = get_at(l, "cameraOptions/zoom", t).map(|v| v.as_f64()).unwrap_or(1000.0);
        let focal = camera::focal_for_zoom(w, z);
        set_at(l, "cameraOptions/aperture", t, KV::Scalar(focal / fs.max(0.01) * w / 1920.0));
    }
    if let Some(pos) = v3_p(p, "position") {
        set_at(l, "transform/position", t, KV::Vec3(pos));
    }
    if let Some(poi) = v3_p(p, "poi").or_else(|| v3_p(p, "pointOfInterest")) {
        set_at(l, "transform/poi", t, KV::Vec3(poi));
    }
    if let Some(two) = two_node_p(p) {
        let was = l.auto_orient == AutoOrient::TowardsPointOfInterest;
        if two != was {
            let pos = Vec3::from(get_at(l, "transform/position", t).map(|v| v.as_vec3()).unwrap_or([0.0; 3]));
            let zoom = get_at(l, "cameraOptions/zoom", t).map(|v| v.as_f64()).unwrap_or(1000.0);
            if two {
                // Keep the view: put the POI where the camera looks, clear the orientation.
                let o = get_at(l, "transform/orientation", t).map(|v| v.as_vec3()).unwrap_or([0.0; 3]);
                let fwd = Mat4::orientation(Vec3::from(o)).apply_vec(vec3(0.0, 0.0, 1.0));
                let poi = pos + fwd * zoom;
                set_at(l, "transform/poi", t, KV::Vec3([poi.x, poi.y, poi.z]));
                set_at(l, "transform/orientation", t, KV::Vec3([0.0; 3]));
                l.auto_orient = AutoOrient::TowardsPointOfInterest;
            } else {
                let poi = Vec3::from(get_at(l, "transform/poi", t).map(|v| v.as_vec3()).unwrap_or([0.0; 3]));
                set_at(l, "transform/orientation", t, KV::Vec3(orientation_for(poi - pos)));
                l.auto_orient = AutoOrient::Off;
            }
        }
    } else if p.get("type").is_some() {
        return Err(bad(cmd, "type: oneNode|twoNode"));
    }
    Ok(())
}

fn new_camera(s: &mut Session, p: &Value) -> Result<Value> {
    let cid = comp_id(s, p)?;
    let comp = s.project.comp(cid).ok_or(EngineError::NoComp)?.clone();
    let name = str_p(p, "name").unwrap_or("Camera 1").to_string();
    let t = time_p(s, p, Some(&comp))?;
    let id = s.edit("New Camera", None, |proj, st| {
        let mut l = build::layer(proj, &comp, &name, LayerSource::Camera, (comp.width, comp.height), None);
        apply_camera(&mut l, &comp, p, t, "layer.newCamera")?;
        insert_layer(proj, st, cid, l)
    })?;
    Ok(json!({"layer": id.0}))
}

/// The camera or light layer a settings command targets.
fn target(s: &Session, p: &Value, cmd: &str, want_camera: bool) -> Result<(ItemId, LayerId)> {
    let (cid, lid) = layer_p(s, p, cmd)?;
    let l = s.project.comp(cid).and_then(|c| c.layer(lid)).ok_or(EngineError::NoComp)?;
    let ok = if want_camera { l.is_camera() } else { l.is_light() };
    if !ok {
        return Err(bad(cmd, format!("layer `{}` is not a {}", l.name, if want_camera { "camera" } else { "light" })));
    }
    Ok((cid, lid))
}

fn camera_settings(s: &mut Session, p: &Value) -> Result<Value> {
    let (cid, lid) = target(s, p, "layer.cameraSettings", true)?;
    let comp = s.project.comp(cid).ok_or(EngineError::NoComp)?.clone();
    let t = time_p(s, p, Some(&comp))?;
    let name = str_p(p, "name").map(str::to_string);
    s.edit("Camera Settings", None, |proj, _| {
        let l = layer_mut(proj, cid, lid)?;
        if let Some(n) = &name {
            l.name = n.clone();
        }
        apply_camera(l, &comp, p, t, "layer.cameraSettings")
    })?;
    Ok(Value::Null)
}

fn has_selected_camera(s: &Session) -> std::result::Result<(), String> {
    let (cid, lid) = target(s, &Value::Null, "layer.resetCameraPose", true).map_err(|error| error.to_string())?;
    if s.project.comp(cid).and_then(|comp| comp.layer(lid)).is_some_and(|layer| !layer.switches.locked) {
        Ok(())
    } else {
        Err("unlock the selected camera".into())
    }
}

fn reset_camera_pose(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "layer.resetCameraPose";
    let (cid, lid) = target(s, p, CMD, true)?;
    let comp = s.project.comp(cid).ok_or(EngineError::NoComp)?;
    let layer = comp.layer(lid).ok_or(EngineError::NoComp)?;
    if layer.switches.locked {
        return Err(bad(CMD, "the layer is locked"));
    }
    let t = time_p(s, p, Some(comp))?;
    let ctx = super::expr_tools::eval_ctx(s, cid, comp, t);
    let inv = camera::parent_world(&ctx, layer).inverse().ok_or_else(|| bad(CMD, "the parent transform cannot be inverted"))?;
    let zoom = camera::layer_camera(&ctx, layer).zoom;
    let centre = vec3(f64::from(comp.width) * 0.5, f64::from(comp.height) * 0.5, 0.0);
    let forward = vec3(0.0, 0.0, 1.0);
    let down = vec3(0.0, 1.0, 0.0);
    let eye = inv.apply(centre - forward * zoom);
    let poi = inv.apply(centre);
    let aim = camera::basis_rotation(inv.apply_vec(forward), inv.apply_vec(down));
    // A two-node camera adds its POI basis before Orientation. Store only the correction.
    let orient = if camera::is_two_node(layer) { camera::basis_rotation(poi - eye, down).transpose() * aim } else { aim };
    let orient = orient.orientation_angles();
    s.edit("Reset Camera Pose", None, |project, _| {
        let layer = layer_mut(project, cid, lid)?;
        let local_time = layer.layer_time(t);
        if let Some(transform) = layer.transform_mut() {
            super::layer::update_position(transform, local_time, |_| [eye.x, eye.y, eye.z]);
        }
        set_at(layer, "transform/poi", t, KV::Vec3([poi.x, poi.y, poi.z]));
        set_at(layer, "transform/orientation", t, KV::Vec3([orient.x, orient.y, orient.z]));
        for path in ["transform/rotationX", "transform/rotationY", "transform/rotation"] {
            set_at(layer, path, t, KV::Scalar(0.0));
        }
        Ok(())
    })?;
    Ok(Value::Null)
}

// lights

fn light_kind_p(p: &Value, k: &str) -> Option<LightKind> {
    let v = str_p(p, k)?;
    LightKind::ALL.into_iter().find(|l| l.label().eq_ignore_ascii_case(v.trim()))
}

fn apply_light(l: &mut Layer, p: &Value, t: Tick, cmd: &str) -> Result<()> {
    if let Some(c) = color_p(p, "color") {
        set_at(l, "lightOptions/color", t, KV::Color([c[0] as f64, c[1] as f64, c[2] as f64, 1.0]));
    }
    for k in ["intensity", "coneAngle", "coneFeather", "radius", "falloffDistance", "shadowDarkness", "shadowDiffusion"] {
        if let Some(v) = f_p(p, k) {
            set_at(l, &format!("lightOptions/{k}"), t, KV::Scalar(v));
        }
    }
    if let Some(v) = b_p(p, "castsShadows") {
        set_at(l, "lightOptions/castsShadows", t, KV::Bool(v));
    }
    if let Some(f) = p.get("falloff") {
        let i = match f {
            Value::Number(n) => n.as_u64().map(|v| v as u32),
            Value::String(s) => {
                let k = s.to_ascii_lowercase();
                if k.starts_with("none") {
                    Some(0)
                } else if k.starts_with("smooth") {
                    Some(1)
                } else if k.starts_with("inverse") {
                    Some(2)
                } else {
                    None
                }
            }
            _ => None,
        }
        .filter(|i| *i <= 2)
        .ok_or_else(|| bad(cmd, "falloff: None|Smooth|Inverse Square Clamped"))?;
        set_at(l, "lightOptions/falloff", t, KV::Enum(i));
    }
    if let Some(pos) = v3_p(p, "position") {
        set_at(l, "transform/position", t, KV::Vec3(pos));
    }
    if let Some(poi) = v3_p(p, "poi").or_else(|| v3_p(p, "pointOfInterest")) {
        set_at(l, "transform/poi", t, KV::Vec3(poi));
    }
    Ok(())
}

fn new_light(s: &mut Session, p: &Value) -> Result<Value> {
    let cid = comp_id(s, p)?;
    let comp = s.project.comp(cid).ok_or(EngineError::NoComp)?.clone();
    let kind = match p.get("kind").or_else(|| p.get("type")) {
        Some(_) => {
            light_kind_p(p, "kind").or_else(|| light_kind_p(p, "type")).ok_or_else(|| bad("layer.newLight", "kind: Parallel|Spot|Point|Ambient|Environment"))?
        }
        None => LightKind::Spot,
    };
    let name = str_p(p, "name").unwrap_or("Light 1").to_string();
    let t = time_p(s, p, Some(&comp))?;
    // Only the Advanced 3D renderer lights with Environment lights, so adding one switches a
    // Classic 3D comp to it, like After Effects (inside the adding edit: one undo step).
    let env = kind == LightKind::Environment;
    let (id, switched) = s.edit("New Light", None, |proj, st| {
        let mut l = build::layer(proj, &comp, &name, LayerSource::Light { kind }, (comp.width, comp.height), None);
        apply_light(&mut l, p, t, "layer.newLight")?;
        let id = insert_layer(proj, st, cid, l)?;
        Ok((id, if env { use_advanced_3d(proj, cid)? } else { false }))
    })?;
    report_switch(s, cid, switched, "which Environment lights need to light the scene");
    Ok(json!({"layer": id.0, "advanced3d": env}))
}

fn light_settings(s: &mut Session, p: &Value) -> Result<Value> {
    let (cid, lid) = target(s, p, "layer.lightSettings", false)?;
    let comp = s.project.comp(cid).ok_or(EngineError::NoComp)?.clone();
    let t = time_p(s, p, Some(&comp))?;
    let name = str_p(p, "name").map(str::to_string);
    let kind = match p.get("kind").or_else(|| p.get("type")) {
        Some(_) => Some(
            light_kind_p(p, "kind")
                .or_else(|| light_kind_p(p, "type"))
                .ok_or_else(|| bad("layer.lightSettings", "kind: Parallel|Spot|Point|Ambient|Environment"))?,
        ),
        None => None,
    };
    let switched = s.edit("Light Settings", None, |proj, _| {
        let old = proj.comp(cid).and_then(|c| c.layer(lid)).cloned().ok_or(EngineError::NoComp)?;
        let mut l = old.clone();
        if let Some(k) = kind
            && old.source != (LayerSource::Light { kind: k })
        {
            // Light Type change: rebuild the light's groups, carrying over shared values.
            let fresh = build::layer(proj, &comp, &old.name, LayerSource::Light { kind: k }, (comp.width, comp.height), None);
            l.source = fresh.source.clone();
            l.auto_orient = fresh.auto_orient;
            l.props = fresh.props;
            for path in [
                "transform/position",
                "transform/poi",
                "transform/orientation",
                "transform/rotationX",
                "transform/rotationY",
                "transform/rotation",
                "lightOptions/intensity",
                "lightOptions/color",
                "lightOptions/coneAngle",
                "lightOptions/coneFeather",
                "lightOptions/falloff",
                "lightOptions/radius",
                "lightOptions/falloffDistance",
                "lightOptions/castsShadows",
                "lightOptions/shadowDarkness",
                "lightOptions/shadowDiffusion",
            ] {
                if let (Some(src), Some(dst)) = (old.props.prop(path), l.props.prop_mut(path)) {
                    dst.value = src.value.clone();
                    dst.keys = src.keys.clone();
                    dst.expr = src.expr.clone();
                }
            }
        }
        if let Some(n) = &name {
            l.name = n.clone();
        }
        apply_light(&mut l, p, t, "layer.lightSettings")?;
        // A light that becomes an Environment light switches a Classic 3D comp to Advanced 3D,
        // like adding one does; editing one that already is leaves the renderer to the user.
        let was_env = matches!(old.source, LayerSource::Light { kind: LightKind::Environment });
        let is_env = matches!(l.source, LayerSource::Light { kind: LightKind::Environment });
        *layer_mut(proj, cid, lid)? = l;
        Ok(if !was_env && is_env { use_advanced_3d(proj, cid)? } else { false })
    })?;
    report_switch(s, cid, switched, "which Environment lights need to light the scene");
    Ok(Value::Null)
}

// 3D views

fn views(s: &mut Session, cid: ItemId) -> &mut Views3D {
    s.state.views3d.entry(cid).or_default()
}

fn view_p(p: &Value, cmd: &str) -> Result<View3D> {
    let v = str_p(p, "view").ok_or_else(|| bad(cmd, "missing `view` (activeCamera|default|front|left|top|back|right|bottom|custom1|custom2|custom3)"))?;
    View3D::from_id(v).ok_or_else(|| bad(cmd, format!("unknown view `{v}`")))
}

fn switch_view(s: &mut Session, cid: ItemId, v: View3D) -> Value {
    let vs = views(s, cid);
    if vs.current != v {
        vs.last = vs.current;
        vs.current = v;
    }
    json!({"view": v.id()})
}

/// The camera layer a view command names with `layer` (an id or a name): the Active Camera view
/// then looks through that layer instead of the comp's active camera. `None` without `layer`.
fn camera_layer_p(s: &Session, cid: ItemId, p: &Value, v: View3D, cmd: &str) -> Result<Option<LayerId>> {
    let Some(l) = p.get("layer").filter(|l| !l.is_null()) else { return Ok(None) };
    if v != View3D::ActiveCamera {
        return Err(bad(cmd, "`layer` picks a camera layer for the activeCamera view"));
    }
    let comp = s.project.comp(cid).ok_or(EngineError::NoComp)?;
    resolve_camera_layer(comp, l).map(Some).ok_or_else(|| bad(cmd, format!("`{l}` is not a camera layer of the comp")))
}

/// Resolve a camera layer reference (id, `#n` or name). A name picks the first camera layer of
/// that name, so a layer of another kind with the same name above it does not hide the camera.
/// `#n` and `@n` name their layer by place or id whatever the layers are called: a camera named
/// `#1` does not take the reference away from the first layer.
fn resolve_camera_layer(comp: &Comp, v: &Value) -> Option<LayerId> {
    if let Value::String(name) = v
        && !name.starts_with('#')
        && super::id_ref(v).is_none()
        && let Some(l) = comp.layers.iter().find(|l| l.is_camera() && &l.name == name)
    {
        return Some(l.id);
    }
    super::resolve_layer(comp, v).filter(|id| comp.layer(*id).is_some_and(Layer::is_camera))
}

fn set_3d_view(s: &mut Session, p: &Value) -> Result<Value> {
    let cid = comp_id(s, p)?;
    let v = view_p(p, "view.set3DView")?;
    let cam = camera_layer_p(s, cid, p, v, "view.set3DView")?;
    if v == View3D::ActiveCamera {
        let active = views(s, cid).active();
        views(s, cid).pick_camera(active, cam);
    }
    Ok(switch_view(s, cid, v))
}

/// The view of one pane of the View Layout, named by its layout `position` (0 top-left,
/// 1 top-right, 2 bottom-left, 3 bottom-right) or, numbered as before, by `pane`: 0 is the
/// active pane (the same as Switch 3D View), 1 to 3 are positions 0 to 2. The answer echoes a
/// `pane` it was given. UI state, not part of the project.
fn set_pane_view(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "view.setPaneView";
    let cid = comp_id(s, p)?;
    let v = view_p(p, CMD)?;
    let cam = camera_layer_p(s, cid, p, v, CMD)?;
    let active = views(s, cid).active();
    let given = |k: &str| p.get(k).filter(|v| !v.is_null());
    let (pane, pos) = match (given("position"), given("pane")) {
        (Some(_), Some(_)) => return Err(bad(CMD, "give `position` or `pane`, not both")),
        (Some(_), None) => (None, uint_fit::<usize>(p, "position")?.filter(|n| *n <= 3).ok_or_else(|| bad(CMD, "position: 0 to 3"))?),
        (None, Some(_)) => {
            let pane = uint_fit::<usize>(p, "pane")?.filter(|n| *n <= 3).ok_or_else(|| bad(CMD, "pane: 0 (the active pane) to 3"))?;
            (Some(pane), pane.checked_sub(1).unwrap_or(active))
        }
        (None, None) => return Err(bad(CMD, "pane: 0 (the active pane) to 3, or position: 0 to 3")),
    };
    let vs = views(s, cid);
    if v == View3D::ActiveCamera {
        vs.pick_camera(pos, cam);
    }
    if vs.view_at(pos) != v {
        vs.set_view_at(pos, v);
    }
    let mut out = json!({
        "position": pos,
        "view": v.id(),
        "views": [vs.current.id(), vs.view_at(0).id(), vs.view_at(1).id(), vs.view_at(2).id()],
        "positions": (0..4).map(|i| vs.view_at(i).id()).collect::<Vec<_>>(),
        "activePosition": vs.active(),
    });
    if let (Some(n), Some(o)) = (pane, out.as_object_mut()) {
        o.insert("pane".into(), json!(n));
    }
    Ok(out)
}

/// Make a pane of the View Layout the active one (a press in it does this, as in After Effects):
/// the commands that act on the current 3D view (View ▸ Switch 3D View, the camera tools…) then
/// act on it. `position` must be one the layout shows.
fn activate_pane(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "view.activatePane";
    let cid = comp_id(s, p)?;
    let pos = uint_fit::<usize>(p, "position")?.filter(|n| *n <= 3).ok_or_else(|| bad(CMD, "position: 0 to 3"))?;
    let n = s.state.view_layout.max(1);
    let vs = views(s, cid);
    if !vs.shown(n).contains(&pos) {
        return Err(bad(CMD, format!("position {pos} is not shown in the {n}-view layout")));
    }
    vs.activate(pos);
    Ok(json!({"position": pos, "view": vs.current.id()}))
}

macro_rules! view_cmd {
    ($f:ident, $v:expr) => {
        fn $f(s: &mut Session, p: &Value) -> Result<Value> {
            let cid = comp_id(s, p)?;
            Ok(switch_view(s, cid, $v))
        }
    };
}
view_cmd!(view_active_plain, View3D::ActiveCamera);
view_cmd!(view_front, View3D::Front);
view_cmd!(view_left, View3D::Left);
view_cmd!(view_top, View3D::Top);
view_cmd!(view_back, View3D::Back);
view_cmd!(view_right, View3D::Right);
view_cmd!(view_bottom, View3D::Bottom);
view_cmd!(view_custom1, View3D::Custom1);
view_cmd!(view_custom2, View3D::Custom2);
view_cmd!(view_custom3, View3D::Custom3);
view_cmd!(view_default, View3D::Default);

/// View ▸ Switch 3D View ▸ Active Camera: the comp's active camera, not a camera picked by name.
fn view_active(s: &mut Session, p: &Value) -> Result<Value> {
    let cid = comp_id(s, p)?;
    let active = views(s, cid).active();
    views(s, cid).pick_camera(active, None);
    view_active_plain(s, p)
}

fn last_view(s: &mut Session, p: &Value) -> Result<Value> {
    let cid = comp_id(s, p)?;
    let last = views(s, cid).last;
    Ok(switch_view(s, cid, last))
}

fn reset_view(s: &mut Session, p: &Value) -> Result<Value> {
    let cid = comp_id(s, p)?;
    let cur = views(s, cid).current;
    if cur != View3D::ActiveCamera {
        views(s, cid).cams.remove(&cur);
        return Ok(json!({"view": cur.id()}));
    }
    // Active camera: back to the default framing (50 mm-style distance, looking at the centre).
    let comp = s.project.comp(cid).ok_or(EngineError::NoComp)?.clone();
    let t = s.state.times.get(&cid).copied().unwrap_or(Tick::ZERO);
    let active = views(s, cid).active();
    let cam = views(s, cid).through_camera(&comp, t, active).map(|l| l.id).ok_or_else(|| bad("view.reset3DView", "the comp has no camera layer"))?;
    let (w, h) = (comp.width as f64, comp.height as f64);
    s.edit("Reset 3D View", None, |proj, _| {
        let l = layer_mut(proj, cid, cam)?;
        let zoom = get_at(l, "cameraOptions/zoom", t).map(|v| v.as_f64()).unwrap_or(effectcraft_geom::default_camera_zoom(w));
        set_at(l, "transform/position", t, KV::Vec3([w / 2.0, h / 2.0, -zoom]));
        set_at(l, "transform/poi", t, KV::Vec3([w / 2.0, h / 2.0, 0.0]));
        set_at(l, "transform/orientation", t, KV::Vec3([0.0; 3]));
        Ok(())
    })?;
    Ok(json!({"view": "activeCamera"}))
}

fn set_view_camera(s: &mut Session, p: &Value) -> Result<Value> {
    let cid = comp_id(s, p)?;
    let v = view_p(p, "view.set3DViewCamera")?;
    if v == View3D::ActiveCamera {
        return Err(bad("view.set3DViewCamera", "edit the camera layer for the active camera view"));
    }
    let comp = s.project.comp(cid).ok_or(EngineError::NoComp)?;
    let (w, h) = (comp.width as f64, comp.height as f64);
    let vs = views(s, cid);
    let mut c = vs.cam(v, w, h);
    if let Some(e) = v3_p(p, "eye") {
        c.eye = e;
    }
    if let Some(e) = v3_p(p, "poi") {
        c.poi = e;
    }
    if let Some(z) = f_p(p, "zoom") {
        c.zoom = z.max(1e-3);
    }
    vs.cams.insert(v, c);
    Ok(json!({"view": v.id()}))
}

/// Returns the active comp's 3D view state, with the comp size, for the 3D view commands.
fn get_3d(s: &mut Session, p: &Value) -> Result<Value> {
    let cid = comp_id(s, p)?;
    let comp = s.project.comp(cid).ok_or(EngineError::NoComp)?;
    let (w, h) = (comp.width as f64, comp.height as f64);
    let vs = s.state.views3d.get(&cid).cloned().unwrap_or_default();
    let t = s.state.times.get(&cid).copied().unwrap_or(Tick::ZERO);
    let ctx = EvalCtx {
        project: &s.project,
        comp_id: cid,
        comp,
        time: t,
        expr: s.expr.as_deref(),
        footage: None,
        property_overrides: &[],
        media_overrides: &[],
        reads: None,
    };
    let through = vs.through_camera(comp, t, vs.active());
    let cam = match through.filter(|l| comp.active_camera(t).map(|a| a.id) != Some(l.id)) {
        Some(l) => camera::layer_camera(&ctx, l),
        None => vs.override_camera(w, h).unwrap_or_else(|| camera::active_camera(&ctx)),
    };
    let f = cam.forward();
    let lights: Vec<Value> = comp
        .layers
        .iter()
        .filter_map(|l| match l.source {
            LayerSource::Light { kind } => Some(json!({"id": l.id.0, "name": l.name, "kind": kind.label()})),
            _ => None,
        })
        .collect();
    let active = comp.active_camera(t).map(|l| json!({"id": l.id.0, "name": l.name, "twoNode": camera::is_two_node(l)}));
    Ok(json!({
        "view": vs.current.id(),
        "label": vs.pane_label(comp, vs.active()),
        "activePosition": vs.active(),
        "positions": (0..4).map(|i| vs.view_at(i).id()).collect::<Vec<_>>(),
        "views": View3D::ALL.iter().map(|v| v.id()).collect::<Vec<_>>(),
        "camera": {"eye": [cam.eye.x, cam.eye.y, cam.eye.z], "forward": [f.x, f.y, f.z], "zoom": cam.zoom, "ortho": cam.ortho},
        "activeCameraLayer": active,
        "lights": lights,
    }))
}

// camera tools

#[derive(Clone, Copy)]
enum ToolOp {
    Orbit(f64, f64),
    Pan(f64, f64),
    Dolly(f64),
}

/// Which of After Effects' variants of a camera tool runs: what it turns about, pans at or
/// dollies towards (`mode` of `camera.orbit` / `camera.pan` / `camera.dolly`).
#[derive(Clone, Copy, PartialEq, Eq)]
enum ToolMode {
    /// Without `mode`, `camera.dolly` keeps its original behaviour: a camera layer travels with
    /// its point of interest along the view axis, a 3D view approaches its point of interest.
    Plain,
    /// The point under the cursor: Orbit Around Cursor, Pan Under Cursor, Dolly Towards Cursor.
    Cursor,
    /// Dolly to Cursor: towards the point under the cursor, stopping short of it.
    ToCursor,
    /// Orbit Around Scene: the centre of the comp's 3D layers.
    Scene,
    /// The camera's point of interest: Orbit Around Camera POI, Pan Camera POI, Dolly to Camera POI.
    Target,
}

impl ToolMode {
    /// Reads the `mode` parameter of a camera tool into the variant that applies to `op`.
    /// Without a mode, orbit and pan act about the point of interest and dolly moves plainly; an unknown name is an error.
    fn parse(p: &Value, op: ToolOp, cmd: &str) -> Result<ToolMode> {
        let Some(raw) = str_p(p, "mode") else {
            return Ok(match op {
                ToolOp::Dolly(_) => ToolMode::Plain,
                _ => ToolMode::Target,
            });
        };
        let k: String = raw.chars().filter(char::is_ascii_alphanumeric).collect::<String>().to_ascii_lowercase();
        let mode = match (op, k.as_str()) {
            (ToolOp::Orbit(..), "aroundcursor" | "cursor") => ToolMode::Cursor,
            (ToolOp::Orbit(..), "aroundscene" | "scene") => ToolMode::Scene,
            (ToolOp::Orbit(..), "aroundcamerapoi" | "camerapoi" | "aroundcameratarget" | "aroundtarget" | "cameratarget" | "target" | "poi") => {
                ToolMode::Target
            }
            (ToolOp::Pan(..), "undercursor" | "cursor") => ToolMode::Cursor,
            (ToolOp::Pan(..), "camerapoi" | "tocamerapoi" | "tocameratarget" | "totarget" | "cameratarget" | "target" | "poi") => ToolMode::Target,
            (ToolOp::Dolly(_), "towardscursor" | "cursor") => ToolMode::Cursor,
            (ToolOp::Dolly(_), "tocursor") => ToolMode::ToCursor,
            (ToolOp::Dolly(_), "tocamerapoi" | "camerapoi" | "tocameratarget" | "totarget" | "cameratarget" | "target" | "poi") => ToolMode::Target,
            _ => return Err(bad(cmd, format!("unknown mode `{raw}`"))),
        };
        Ok(mode)
    }
}

/// The 3D layers that make up the scene at comp time `t`: active, visible (Video on, not a guide)
/// and with pixels (no cameras, lights or nulls). Solo applies as the renderer's
/// `Renderer::visible_layers` does (`Comp::any_solo`): with a layer soloed, only soloed layers count.
fn scene_layers(comp: &Comp, t: Tick) -> Vec<LayerId> {
    let any_solo = comp.any_solo();
    comp.layers
        .iter()
        .filter(|l| l.is_active_at(t) && l.switches.three_d && l.switches.video && !l.switches.guide && l.source.is_av() && (!any_solo || l.switches.solo))
        .map(|l| l.id)
        .collect()
}

/// World-space rectangles of the layers' content at comp time `t` (for picking the point under
/// the cursor); layers without content bounds are left out.
fn layer_quads(s: &Session, cid: ItemId, ids: &[LayerId], t: Tick) -> Vec<[Vec3; 4]> {
    let Some(comp) = s.project.comp(cid) else { return vec![] };
    let ctx = EvalCtx {
        project: &s.project,
        comp_id: cid,
        comp,
        time: t,
        expr: s.expr.as_deref(),
        footage: None,
        property_overrides: &[],
        media_overrides: &[],
        reads: None,
    };
    comp.layers
        .iter()
        .filter(|l| ids.contains(&l.id))
        .filter_map(|l| {
            let m = ctx.world_matrix(l);
            let [x0, y0, x1, y1] = effectcraft_render::content_bounds(&ctx, l)?;
            Some([m.apply(vec3(x0, y0, 0.0)), m.apply(vec3(x1, y0, 0.0)), m.apply(vec3(x1, y1, 0.0)), m.apply(vec3(x0, y1, 0.0))])
        })
        .collect()
}

/// The world point a camera tool turns about, pans at or dollies towards, for the modes that
/// need one: `point` when given (the UI resolves it once at mouse-down and sends it with every
/// step of the drag), else the scene's centre, or the point under `cursor` (comp pixels; default
/// the comp's centre) as `cam` sees it, falling back to the depth of `poi`.
fn tool_pivot(s: &Session, cid: ItemId, p: &Value, mode: ToolMode, cam: &camera::CameraState, poi: Vec3, t: Tick) -> Option<Vec3> {
    if matches!(mode, ToolMode::Plain | ToolMode::Target) {
        return None;
    }
    if let Some(pt) = v3_p(p, "point").map(Vec3::from).filter(|v| v.x.is_finite() && v.y.is_finite() && v.z.is_finite()) {
        return Some(pt);
    }
    let comp = s.project.comp(cid)?;
    let (w, h) = (comp.width as f64, comp.height as f64);
    let ids = scene_layers(comp, t);
    if mode == ToolMode::Scene {
        let pts = layer_points(s, cid, &ids, t);
        return Some(camera::bounds_center(&pts).unwrap_or(vec3(w / 2.0, h / 2.0, 0.0)));
    }
    let px = v3_p(p, "cursor").map(|c| [c[0], c[1]]).filter(|c| c[0].is_finite() && c[1].is_finite()).unwrap_or([w / 2.0, h / 2.0]);
    Some(camera::point_under(cam, w, h, px, &layer_quads(s, cid, &ids, t), poi))
}

/// The view that viewer navigation (`navigate: true`) moves when the Active Camera view is shown,
/// so the camera layer stays put: the first custom view the user has not changed
/// ([`Views3D::unchanged_custom`]), started where the Active Camera view looks from (the camera
/// layer it looks through, picked by name or the comp's active one, or the default camera without
/// one) and made the current view. Its point of interest is
/// the camera's when it has one (two-node), else the point one Zoom ahead. It starts level, with the
/// world's down on screen as every orbitable view has: a camera's roll is not carried over. A
/// custom view the user changed is never overwritten: with all three changed this refuses and
/// nothing moves.
fn leave_camera_view(s: &mut Session, cid: ItemId, t: Tick, cmd: &str) -> Result<View3D> {
    let v = s.state.views3d.get(&cid).map_or(Some(View3D::Custom1), Views3D::unchanged_custom).ok_or_else(|| {
        bad(
            cmd,
            "Custom Views 1 to 3 have all been changed and navigation never moves the camera layer: reset one (View ▸ Reset 3D View) to orbit from the camera",
        )
    })?;
    let start = s.project.comp(cid).map(|comp| {
        let ctx = EvalCtx {
            project: &s.project,
            comp_id: cid,
            comp,
            time: t,
            expr: s.expr.as_deref(),
            footage: None,
            property_overrides: &[],
            media_overrides: &[],
            reads: None,
        };
        let through = s.state.views3d.get(&cid).map_or_else(|| comp.active_camera(t), |vs| vs.through_camera(comp, t, vs.active()));
        let cam = through.map_or_else(|| camera::active_camera(&ctx), |l| camera::layer_camera(&ctx, l));
        // What the view turns about: a two-node camera's point of interest, at its depth on the
        // view axis (Rotation can turn the camera away from it, and the view starts looking where
        // the camera looks). A camera without one, or with it not in front, gets the point one
        // Zoom ahead, the one its own orbit turns about.
        let ahead = through
            .filter(|l| camera::is_two_node(l))
            .and_then(|l| Some((l, ctx.v3(l, l.transform()?, "poi", [comp.width as f64 / 2.0, comp.height as f64 / 2.0, 0.0]))))
            .map(|(l, poi)| (camera::parent_world(&ctx, l).apply(Vec3::from(poi)) - cam.eye).dot(cam.forward()))
            .filter(|d| d.is_finite() && *d > 1e-6)
            .unwrap_or(cam.zoom);
        ViewCam { eye: camera::arr(cam.eye), poi: camera::arr(cam.eye + cam.forward() * ahead), down: [0.0, 1.0, 0.0], zoom: cam.zoom, ortho: false }
    });
    let vs = views(s, cid);
    if let Some(c) = start {
        vs.cams.insert(v, c);
    }
    vs.last = vs.current;
    vs.current = v;
    Ok(v)
}

/// Applies one orbit, pan or dolly step to the camera layer named by `layer`, else the one the main view looks through (the picked camera, or the active camera), or to the current custom view, about the pivot its mode picks.
/// A step that would leave a non-finite camera is dropped; returns the layer and the view it came from.
fn camera_tool(s: &mut Session, p: &Value, op: ToolOp, cmd: &str, label: &str) -> Result<Value> {
    let cid = comp_id(s, p)?;
    let comp = s.project.comp(cid).ok_or(EngineError::NoComp)?.clone();
    let (w, h) = (comp.width as f64, comp.height as f64);
    let mode = ToolMode::parse(p, op, cmd)?;
    let t = s.state.times.get(&cid).copied().unwrap_or(Tick::ZERO);
    let mut cur = s.state.views3d.get(&cid).map(|v| v.current).unwrap_or_default();
    if cur == View3D::ActiveCamera && p.get("navigate").and_then(Value::as_bool).unwrap_or(false) {
        cur = leave_camera_view(s, cid, t, cmd)?;
    }
    // One step of the tool; a step that would leave a non-finite camera is dropped.
    let apply = |r: &mut Rig, layer: bool, pivot: Option<Vec3>, mode: ToolMode| {
        let before = *r;
        let at = pivot.unwrap_or(r.poi);
        match (op, mode) {
            (ToolOp::Orbit(yaw, pitch), ToolMode::Cursor | ToolMode::Scene | ToolMode::ToCursor) => r.orbit_about(at, yaw, pitch),
            (ToolOp::Orbit(yaw, pitch), _) => r.orbit(yaw, pitch),
            (ToolOp::Pan(dx, dy), ToolMode::Cursor | ToolMode::Scene | ToolMode::ToCursor) => r.pan_at(dx, dy, at),
            (ToolOp::Pan(dx, dy), _) => r.pan(dx, dy),
            (ToolOp::Dolly(a), ToolMode::Plain) => r.dolly(a, layer),
            (ToolOp::Dolly(a), ToolMode::Target) => r.dolly(a, false),
            (ToolOp::Dolly(a), ToolMode::Cursor | ToolMode::Scene) => r.dolly_towards(a, at, false),
            (ToolOp::Dolly(a), ToolMode::ToCursor) => r.dolly_towards(a, at, true),
        }
        if !r.is_finite() {
            *r = before;
        }
    };
    let pivot_json = |pv: Option<Vec3>| pv.map(camera::arr).map_or(Value::Null, |a| json!(a));
    if cur != View3D::ActiveCamera {
        let vc = views(s, cid).cam(cur, w, h);
        let mut r = Rig::from_view(&vc);
        let pivot = tool_pivot(s, cid, p, mode, &vc.state(), r.poi, t);
        apply(&mut r, false, pivot, mode);
        let nc = ViewCam { eye: camera::arr(r.eye), poi: camera::arr(r.poi), zoom: r.zoom, ..vc };
        views(s, cid).cams.insert(cur, nc);
        return Ok(json!({"view": cur.id(), "eye": nc.eye, "poi": nc.poi, "zoom": nc.zoom, "pivot": pivot_json(pivot)}));
    }
    let cam = match p.get("layer") {
        Some(v) => resolve_camera_layer(&comp, v),
        None => {
            let vs = s.state.views3d.get(&cid).cloned().unwrap_or_default();
            vs.through_camera(&comp, t, vs.active()).map(|l| l.id)
        }
    }
    .ok_or_else(|| bad(cmd, "the comp has no active camera layer (Layer ▸ New ▸ Camera), or switch to a custom 3D view"))?;
    // The point under the cursor as the camera layer shows it, in world space (returned, and
    // sent back by the viewer as `point`) and in the camera's parent space (what the rig edits).
    let (pivot, local_pivot, pw) = match comp.layer(cam) {
        Some(l) if !matches!(mode, ToolMode::Plain | ToolMode::Target) => {
            let ctx = EvalCtx {
                project: &s.project,
                comp_id: cid,
                comp: &comp,
                time: t,
                expr: s.expr.as_deref(),
                footage: None,
                property_overrides: &[],
                media_overrides: &[],
                reads: None,
            };
            let state = camera::layer_camera(&ctx, l);
            let pw = camera::parent_world(&ctx, l);
            let poi = match get_at(l, "transform/poi", t) {
                Some(v) if camera::is_two_node(l) => pw.apply(Vec3::from(v.as_vec3())),
                _ => state.eye + state.forward() * state.zoom,
            };
            let world = tool_pivot(s, cid, p, mode, &state, poi, t);
            let local = world.and_then(|w| pw.inverse().map(|m| m.apply(w))).filter(|v| v.x.is_finite() && v.y.is_finite() && v.z.is_finite());
            (world, local, pw)
        }
        _ => (None, None, Mat4::IDENTITY),
    };
    // A parent that cannot be inverted leaves no pivot in the camera's space: work about its
    // point of interest instead, and report that point (the rig's, through the parent) as the one
    // used; sent back as `point`, it lands here again.
    let fallback = pivot.is_some() && local_pivot.is_none();
    let mode = if fallback { ToolMode::Target } else { mode };
    let merge = merge_p(p).map(str::to_string);
    let r = s.edit(label, merge.as_deref(), |proj, _| {
        let l = layer_mut(proj, cid, cam)?;
        let pos = Vec3::from(get_at(l, "transform/position", t).map(|v| v.as_vec3()).unwrap_or([w / 2.0, h / 2.0, -1000.0]));
        let zoom = get_at(l, "cameraOptions/zoom", t).map(|v| v.as_f64()).unwrap_or(1000.0);
        let two = camera::is_two_node(l);
        let o = get_at(l, "transform/orientation", t).map(|v| v.as_vec3()).unwrap_or([0.0; 3]);
        let rx = get_at(l, "transform/rotationX", t).map(|v| v.as_f64()).unwrap_or(0.0);
        let ry = get_at(l, "transform/rotationY", t).map(|v| v.as_f64()).unwrap_or(0.0);
        let poi = if two {
            Vec3::from(get_at(l, "transform/poi", t).map(|v| v.as_vec3()).unwrap_or([w / 2.0, h / 2.0, 0.0]))
        } else {
            let fwd = (Mat4::orientation(Vec3::from(o)) * Mat4::rotation_xyz(rx, ry, 0.0)).apply_vec(vec3(0.0, 0.0, 1.0));
            pos + fwd * zoom
        };
        let used = if fallback { Some(pw.apply(poi)).filter(|v| v.x.is_finite() && v.y.is_finite() && v.z.is_finite()) } else { pivot };
        let mut rig = Rig { eye: pos, poi, zoom, ortho: false };
        apply(&mut rig, true, local_pivot, mode);
        set_at(l, "transform/position", t, KV::Vec3(camera::arr(rig.eye)));
        if two {
            set_at(l, "transform/poi", t, KV::Vec3(camera::arr(rig.poi)));
        } else {
            set_at(l, "transform/orientation", t, KV::Vec3(orientation_for(rig.poi - rig.eye)));
            set_at(l, "transform/rotationX", t, KV::Scalar(0.0));
            set_at(l, "transform/rotationY", t, KV::Scalar(0.0));
        }
        Ok(json!({"layer": cam.0, "position": camera::arr(rig.eye), "poi": camera::arr(rig.poi), "pivot": pivot_json(used)}))
    })?;
    Ok(r)
}

fn orbit(s: &mut Session, p: &Value) -> Result<Value> {
    camera_tool(
        s,
        p,
        ToolOp::Orbit(f_p(p, "yaw").or_else(|| f_p(p, "dx")).unwrap_or(0.0), f_p(p, "pitch").or_else(|| f_p(p, "dy")).unwrap_or(0.0)),
        "camera.orbit",
        "Orbit Camera",
    )
}
fn pan(s: &mut Session, p: &Value) -> Result<Value> {
    camera_tool(s, p, ToolOp::Pan(f_p(p, "dx").unwrap_or(0.0), f_p(p, "dy").unwrap_or(0.0)), "camera.pan", "Pan Camera")
}
fn dolly(s: &mut Session, p: &Value) -> Result<Value> {
    camera_tool(s, p, ToolOp::Dolly(f_p(p, "amount").or_else(|| f_p(p, "dz")).unwrap_or(0.0)), "camera.dolly", "Dolly Camera")
}

/// Layer ▸ Transform ▸ Auto-Orient: off | alongPath | towardsCamera (3D layers) |
/// towardsPointOfInterest (cameras and spot/parallel lights).
fn auto_orient(s: &mut Session, p: &Value) -> Result<Value> {
    let (cid, ids) = super::layers_p(s, p)?;
    if ids.is_empty() {
        return Err(bad("layer.autoOrient", "select a layer first"));
    }
    let raw = str_p(p, "mode").ok_or_else(|| bad("layer.autoOrient", "missing `mode` (off|alongPath|towardsCamera|towardsPointOfInterest)"))?;
    let k = raw.to_ascii_lowercase().replace([' ', '-', '_'], "");
    let mode = match k.as_str() {
        "off" => AutoOrient::Off,
        "alongpath" | "orientalongpath" => AutoOrient::AlongPath,
        "towardscamera" | "orienttowardscamera" => AutoOrient::TowardsCamera,
        "towardspointofinterest" | "towardspoi" | "orienttowardspointofinterest" => AutoOrient::TowardsPointOfInterest,
        _ => return Err(bad("layer.autoOrient", format!("unknown mode `{raw}`"))),
    };
    s.edit("Auto-Orient", None, |proj, _| {
        let comp = proj.comp_mut(cid).ok_or(EngineError::NoComp)?;
        for l in comp.layers.iter_mut_where(|l| ids.contains(&l.id)) {
            let rig = l.is_camera() || l.is_light();
            let ok = match mode {
                AutoOrient::Off | AutoOrient::AlongPath => true,
                AutoOrient::TowardsCamera => !rig,
                AutoOrient::TowardsPointOfInterest => rig && l.transform().is_some_and(|t| t.get("poi").is_some()),
            };
            if !ok {
                return Err(bad("layer.autoOrient", format!("`{raw}` is not available for layer `{}`", l.name)));
            }
            l.auto_orient = mode;
        }
        Ok(())
    })?;
    Ok(Value::Null)
}

// look at / camera from view

/// World-space points spanning the layers' content at comp time `t` (content-box corners
/// through each layer's world matrix; cameras and lights contribute their position).
fn layer_points(s: &Session, cid: ItemId, ids: &[LayerId], t: Tick) -> Vec<Vec3> {
    let Some(comp) = s.project.comp(cid) else { return vec![] };
    let ctx = EvalCtx {
        project: &s.project,
        comp_id: cid,
        comp,
        time: t,
        expr: s.expr.as_deref(),
        footage: None,
        property_overrides: &[],
        media_overrides: &[],
        reads: None,
    };
    let mut out = vec![];
    for l in comp.layers.iter().filter(|l| ids.contains(&l.id)) {
        let m = ctx.world_matrix(l);
        match effectcraft_render::content_bounds(&ctx, l) {
            Some([x0, y0, x1, y1]) => {
                for (x, y) in [(x0, y0), (x1, y0), (x1, y1), (x0, y1)] {
                    out.push(m.apply(vec3(x, y, 0.0)));
                }
            }
            None => out.push(m.apply(Vec3::ZERO)),
        }
    }
    out
}

fn look_at(s: &mut Session, p: &Value, all: bool) -> Result<Value> {
    let cmd = if all { "view.lookAtAll" } else { "view.lookAtSelected" };
    let cid = comp_id(s, p)?;
    let comp = s.project.comp(cid).ok_or(EngineError::NoComp)?.clone();
    let t = s.state.times.get(&cid).copied().unwrap_or(Tick::ZERO);
    let ids: Vec<LayerId> = if all {
        comp.layers.iter().filter(|l| l.is_active_at(t) && !l.is_camera() && !l.is_light()).map(|l| l.id).collect()
    } else {
        let (_, sel) = super::layers_p(s, p)?;
        sel
    };
    if ids.is_empty() {
        return Err(bad(cmd, if all { "the composition has no visible layers" } else { "select layers first" }));
    }
    let pts = layer_points(s, cid, &ids, t);
    let (mut lo, mut hi) = (vec3(f64::MAX, f64::MAX, f64::MAX), vec3(f64::MIN, f64::MIN, f64::MIN));
    for q in &pts {
        lo = vec3(lo.x.min(q.x), lo.y.min(q.y), lo.z.min(q.z));
        hi = vec3(hi.x.max(q.x), hi.y.max(q.y), hi.z.max(q.z));
    }
    let c = (lo + hi) * 0.5;
    let r = ((hi - lo).length() * 0.5).max(1.0);
    let (w, h) = (comp.width as f64, comp.height as f64);
    let fit = w.min(h);
    let cur = s.state.views3d.get(&cid).map(|v| v.current).unwrap_or_default();
    if !comp.has_3d() {
        // 2D: frame the layers in the viewer (zoom and pan to their comp-space bounds).
        let rect = [lo.x, lo.y, hi.x, hi.y];
        super::frontend(s, "view.lookAt", &json!({"rect": rect}))?;
        return Ok(json!({"rect": rect}));
    }
    if cur != View3D::ActiveCamera {
        let vs = views(s, cid);
        let mut vc = vs.cam(cur, w, h);
        let fwd = (Vec3::from(vc.poi) - Vec3::from(vc.eye)).normalize();
        if vc.ortho {
            vc.zoom = fit / (2.2 * r);
            vc.eye = camera::arr(c - fwd * 10_000.0);
        } else {
            vc.eye = camera::arr(c - fwd * (vc.zoom * r * 2.2 / fit));
        }
        vc.poi = camera::arr(c);
        vs.cams.insert(cur, vc);
        return Ok(json!({"view": cur.id(), "eye": vc.eye, "poi": vc.poi, "zoom": vc.zoom}));
    }
    let active = views(s, cid).active();
    let cam = views(s, cid).through_camera(&comp, t, active).map(|l| l.id);
    let cam = cam.ok_or_else(|| bad(cmd, "the comp has no camera layer: switch to a 3D view (View ▸ Switch 3D View)"))?;
    s.edit(if all { "Look at All Layers" } else { "Look at Selected Layers" }, None, |proj, _| {
        let l = layer_mut(proj, cid, cam)?;
        let pos = Vec3::from(get_at(l, "transform/position", t).map(|v| v.as_vec3()).unwrap_or([w / 2.0, h / 2.0, -1000.0]));
        let zoom = get_at(l, "cameraOptions/zoom", t).map(|v| v.as_f64()).unwrap_or(1000.0);
        let two = camera::is_two_node(l);
        let fwd = if two {
            let poi = Vec3::from(get_at(l, "transform/poi", t).map(|v| v.as_vec3()).unwrap_or([w / 2.0, h / 2.0, 0.0]));
            (poi - pos).normalize()
        } else {
            let o = get_at(l, "transform/orientation", t).map(|v| v.as_vec3()).unwrap_or([0.0; 3]);
            Mat4::orientation(Vec3::from(o)).apply_vec(vec3(0.0, 0.0, 1.0)).normalize()
        };
        let eye = c - fwd * (zoom * r * 2.2 / fit);
        set_at(l, "transform/position", t, KV::Vec3(camera::arr(eye)));
        if two {
            set_at(l, "transform/poi", t, KV::Vec3(camera::arr(c)));
        }
        Ok(json!({"layer": cam.0, "position": camera::arr(eye), "poi": camera::arr(c)}))
    })
}

/// Layer ▸ Camera ▸ Create Camera from 3D View: a two-node camera matching the current 3D view.
fn camera_from_view(s: &mut Session, p: &Value) -> Result<Value> {
    let cid = comp_id(s, p)?;
    let comp = s.project.comp(cid).ok_or(EngineError::NoComp)?.clone();
    let (w, h) = (comp.width as f64, comp.height as f64);
    let cur = s.state.views3d.get(&cid).map(|v| v.current).unwrap_or_default();
    if cur == View3D::ActiveCamera {
        return Err(bad("camera.fromView", "switch to a 3D view first (View ▸ Switch 3D View)"));
    }
    let vc = s.state.views3d.get(&cid).cloned().unwrap_or_default().cam(cur, w, h);
    let poi = Vec3::from(vc.poi);
    let fwd = (poi - Vec3::from(vc.eye)).normalize();
    let zoom = if vc.ortho { effectcraft_geom::default_camera_zoom(w) } else { vc.zoom };
    let eye = if vc.ortho { poi - fwd * zoom } else { Vec3::from(vc.eye) };
    let t = s.state.times.get(&cid).copied().unwrap_or(Tick::ZERO);
    let name = comp.unique_layer_name("Camera 1");
    let params = json!({"position": camera::arr(eye), "poi": camera::arr(poi), "zoom": zoom});
    let id = s.edit("Create Camera from 3D View", None, |proj, st| {
        let mut l = build::layer(proj, &comp, &name, LayerSource::Camera, (comp.width, comp.height), None);
        apply_camera(&mut l, &comp, &params, t, "camera.fromView")?;
        insert_layer(proj, st, cid, l)
    })?;
    // Look through the new camera by picking it, as `view.set3DView` with `layer` does. It is
    // inserted above the selected layer, so an enabled camera higher in the stack would stay the
    // comp's active camera and the main view would keep looking through that one.
    let active = views(s, cid).active();
    views(s, cid).pick_camera(active, Some(id));
    switch_view(s, cid, View3D::ActiveCamera);
    Ok(json!({"layer": id.0, "from": cur.id()}))
}

/// Returns the command specs of the 3D commands, including the eight camera tools.
pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            "layer.autoOrient",
            "Auto-Orient...",
            ["Layer", "Transform"],
            Some("Cmd+Alt+O"),
            "{mode: off|alongPath|towardsCamera|towardsPointOfInterest, layers?}",
            super::has_layers,
            auto_orient
        ),
        cmd!(
            "layer.newLight",
            "Light...",
            ["Layer", "New"],
            Some("Cmd+Alt+Shift+L"),
            "{kind?: Parallel|Spot|Point|Ambient|Environment (default Spot; Environment lights and reflects from an equirectangular image layer: prop.set its lightOptions/source to that layer's id, or leave it empty for the comp's Environment Layer or a flat default environment of its colour and intensity, see layer.environment; an Environment light switches a Classic 3D comp to Advanced 3D), name?, color?, intensity?, coneAngle?, coneFeather?, falloff?: None|Smooth|Inverse Square Clamped, radius?, falloffDistance?, castsShadows?, shadowDarkness?, shadowDiffusion?, position? [x,y,z], poi? [x,y,z]}",
            has_comp,
            new_light
        ),
        cmd!(
            "layer.newCamera",
            "Camera...",
            ["Layer", "New"],
            Some("Cmd+Alt+Shift+C"),
            "{name?, type?: oneNode|twoNode (default twoNode), preset?: 15mm|20mm|24mm|28mm|35mm|50mm|80mm|135mm|200mm, zoom?, focalLength? mm, angleOfView? deg, dof?, focusDistance?, aperture?, fStop?, blurLevel?, lockToZoom?, position? [x,y,z], poi? [x,y,z]}",
            has_comp,
            new_camera
        ),
        cmd!(
            "layer.cameraSettings",
            "Camera Settings...",
            ["Layer", "Camera"],
            None,
            "{layer?, name?, type?, preset?, zoom?, focalLength?, angleOfView?, dof?, focusDistance?, aperture?, fStop?, blurLevel?, position?, poi?}",
            has_comp,
            camera_settings
        ),
        cmd!(
            "layer.resetCameraPose",
            "Reset Camera Pose at Current Time",
            ["Layer", "Camera"],
            None,
            "{layer?, comp?, time?: seconds, frame?}: resets camera position, point of interest, orientation and rotation at the target time using the current lens",
            has_selected_camera,
            reset_camera_pose
        ),
        cmd!(
            "layer.lightSettings",
            "Light Settings...",
            [],
            None,
            "{layer?, name?, kind?: Parallel|Spot|Point|Ambient|Environment (changing to Environment switches a Classic 3D comp to Advanced 3D), color?, intensity?, coneAngle?, coneFeather?, falloff?, radius?, falloffDistance?, castsShadows?, shadowDarkness?, shadowDiffusion?, position?, poi?}",
            has_comp,
            light_settings
        ),
        cmd!(
            "view.set3DView",
            "Switch 3D View",
            [],
            None,
            "{view: activeCamera|default|front|left|top|back|right|bottom|custom1|custom2|custom3, layer? (camera layer for activeCamera), comp?}",
            has_comp,
            set_3d_view
        ),
        cmd!(
            "view.setPaneView",
            "Set View of Pane",
            [],
            None,
            "{pane?: 0 (the active pane) | 1 | 2 | 3 (= position pane - 1), position?: 0..3 (top-left, top-right, bottom-left, bottom-right; instead of pane), view: activeCamera|default|front|left|top|back|right|bottom|custom1|custom2|custom3, layer? (camera layer for activeCamera), comp?} → {position, view, views, positions, activePosition, pane (when given)}",
            has_comp,
            set_pane_view
        ),
        cmd!(
            "view.activatePane",
            "Activate Pane",
            [],
            None,
            "{position: 0..3 (a pane the view layout shows: top-left, top-right, bottom-left, bottom-right), comp?} → {position, view}",
            has_comp,
            activate_pane
        ),
        cmd!("view.3d.activeCamera", "Active Camera", ["View", "Switch 3D View"], Some("F12"), "{comp?}", has_comp, view_active),
        cmd!("view.3d.default", "Default", ["View", "Switch 3D View"], None, "{comp?}", has_comp, view_default),
        cmd!("view.3d.front", "Front", ["View", "Switch 3D View"], Some("F10"), "{comp?}", has_comp, view_front),
        cmd!("view.3d.left", "Left", ["View", "Switch 3D View"], None, "{comp?}", has_comp, view_left),
        cmd!("view.3d.top", "Top", ["View", "Switch 3D View"], None, "{comp?}", has_comp, view_top),
        cmd!("view.3d.back", "Back", ["View", "Switch 3D View"], None, "{comp?}", has_comp, view_back),
        cmd!("view.3d.right", "Right", ["View", "Switch 3D View"], None, "{comp?}", has_comp, view_right),
        cmd!("view.3d.bottom", "Bottom", ["View", "Switch 3D View"], None, "{comp?}", has_comp, view_bottom),
        cmd!("view.3d.custom1", "Custom View 1", ["View", "Switch 3D View"], Some("F11"), "{comp?}", has_comp, view_custom1),
        cmd!("view.3d.custom2", "Custom View 2", ["View", "Switch 3D View"], None, "{comp?}", has_comp, view_custom2),
        cmd!("view.3d.custom3", "Custom View 3", ["View", "Switch 3D View"], None, "{comp?}", has_comp, view_custom3),
        cmd!("view.3d.last", "Switch to Last 3D View", ["View"], None, "{comp?}", has_comp, last_view),
        cmd!("view.lookAtSelected", "Look at Selected Layers", ["View"], Some("Cmd+Alt+Shift+\\"), "{comp?, layers?}", super::has_layers, |s, p| look_at(
            s, p, false
        )),
        cmd!("view.lookAtAll", "Look at All Layers", ["View"], None, "{comp?}", has_comp, |s, p| look_at(s, p, true)),
        cmd!("camera.fromView", "Create Camera from 3D View", ["Layer", "Camera"], None, "{comp?}", has_comp, camera_from_view),
        cmd!("view.reset3DView", "Reset 3D View", ["View"], None, "{comp?}", has_comp, reset_view),
        cmd!("view.set3DViewCamera", "Set 3D View Camera", [], None, "{view, eye? [x,y,z], poi? [x,y,z], zoom?}", has_comp, set_view_camera),
        cmd!(
            "camera.orbit",
            "Orbit Camera",
            [],
            None,
            "{yaw|dx deg, pitch|dy deg, mode?: aroundCursor|aroundScene|aroundCameraPoi (default; alias aroundCameraTarget), cursor? [x,y] comp px, point? [x,y,z] pivot, layer?, merge?, navigate?: bool} — current 3D view (camera layer in Active Camera; with navigate: true the camera layer never moves, Active Camera switches to the first custom view not yet changed, started at the camera, and refuses when all three are changed); returns `pivot`, the world point used (null when the tool works about the point of interest)",
            has_comp,
            orbit
        ),
        cmd!(
            "camera.pan",
            "Pan Camera",
            [],
            None,
            "{dx, dy (comp px), mode?: underCursor|cameraPoi (default; alias toCameraTarget), cursor? [x,y], point? [x,y,z], layer?, merge?, navigate?: bool (as for camera.orbit)} — returns `pivot` (null: the point of interest)",
            has_comp,
            pan
        ),
        cmd!(
            "camera.dolly",
            "Dolly Camera",
            [],
            None,
            "{amount (px, + = forward), mode?: towardsCursor|toCursor|toCameraPoi (alias toCameraTarget; default: along the view axis), cursor? [x,y], point? [x,y,z], layer?, merge?, navigate?: bool (as for camera.orbit)} — returns `pivot` (null: the point of interest or, without mode, the view axis)",
            has_comp,
            dolly
        ),
        query!(
            "view.get3D",
            "3D View State",
            "{comp?} → current 3D view (the active pane's), activePosition, view of each position, view camera, active camera layer, lights",
            get_3d
        ),
    ]
}
