//! 3D commands: cameras, lights, views, camera tools (with undo/redo), and the 3D demo comp.

use effectcraft_project::{AutoOrient, LayerSource, LightKind, Renderer};
use effectcraft_render::three_d::View3D;
use serde_json::json;

use crate::Session;

fn session() -> Session {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "C", "width": 640, "height": 360, "duration": 2})).unwrap();
    s
}

#[test]
fn auto_orient_command() {
    let mut s = session();
    let cam = s.execute("layer.newCamera", json!({})).unwrap()["layer"].as_u64().unwrap();
    assert!(s.execute("layer.autoOrient", json!({"layer": cam, "mode": "towardsCamera"})).is_err());
    s.execute("layer.autoOrient", json!({"layer": cam, "mode": "off"})).unwrap();
    assert!(!effectcraft_render::three_d::camera::is_two_node(&s.active_comp().unwrap().layers[0]));
}

/// Layers in the active comp.
pub(crate) fn layer_count(s: &Session) -> usize {
    s.active_comp().unwrap().layers.len()
}

fn prop(s: &Session, layer: u64, path: &str) -> effectcraft_keyframe::Value {
    let l = s.active_comp().unwrap().layer(effectcraft_project::LayerId(layer)).unwrap();
    l.props.prop(path).unwrap_or_else(|| panic!("no {path}")).value.clone()
}

#[test]
fn new_camera_with_preset_undo_redo() {
    let mut s = session();
    let r = s.execute("layer.newCamera", json!({"preset": "35mm"})).unwrap();
    let id = r["layer"].as_u64().unwrap();
    let zoom = prop(&s, id, "cameraOptions/zoom").as_f64();
    assert!((zoom - 640.0 * 35.0 / 36.0).abs() < 1e-9);
    assert_eq!(prop(&s, id, "cameraOptions/focusDistance").as_f64(), zoom);
    assert!(s.undo());
    assert_eq!(layer_count(&s), 0);
    assert!(s.redo());
    assert_eq!(layer_count(&s), 1);
    assert!(s.execute("layer.newCamera", json!({"preset": "13mm-fisheye"})).is_err());
}

#[test]
fn camera_settings_one_node_keeps_view() {
    let mut s = session();
    let id = s.execute("layer.newCamera", json!({"poi": [100, 50, 0], "position": [320, 180, -400]})).unwrap()["layer"].as_u64().unwrap();
    let cid = s.active_comp_id().unwrap();
    let fwd = |s: &Session| {
        let c = s.project.comp(cid).unwrap();
        let ctx = effectcraft_render::EvalCtx::new(&s.project, cid, c, s.time());
        effectcraft_render::three_d::active_camera(&ctx).forward()
    };
    let before = fwd(&s);
    s.execute("layer.cameraSettings", json!({"layer": id, "type": "oneNode", "dof": true, "aperture": 30})).unwrap();
    let l = s.active_comp().unwrap().layers[0].clone();
    assert_eq!(l.auto_orient, AutoOrient::Off);
    assert!((fwd(&s) - before).length() < 1e-9, "one-node camera keeps looking the same way");
    s.undo();
    let l = s.active_comp().unwrap().layers[0].clone();
    assert_eq!(l.auto_orient, AutoOrient::TowardsPointOfInterest);
    assert!(!prop(&s, id, "cameraOptions/dof").as_bool());
}

#[test]
fn reset_camera_pose_edits_only_the_current_frame_and_keeps_the_lens() {
    let mut s = session();
    let camera = s.execute("layer.newCamera", json!({"zoom": 720, "dof": true})).unwrap()["layer"].as_u64().unwrap();
    let path = "transform/position";
    s.execute("prop.addKey", json!({"layer": camera, "path": path, "time": 0.0, "value": [10, 20, -300]})).unwrap();
    s.execute("prop.addKey", json!({"layer": camera, "path": path, "time": 1.0, "value": [40, 50, -350]})).unwrap();
    s.execute("time.set", json!({"time": 1.0})).unwrap();
    let keys = |s: &Session| s.active_comp().unwrap().layer(effectcraft_project::LayerId(camera)).unwrap().props.prop(path).unwrap().keys.clone();
    let original = keys(&s);

    s.execute_checked("layer.resetCameraPose", json!({"layer": camera})).unwrap();
    let reset = keys(&s);
    assert_eq!(reset.len(), original.len());
    assert_eq!(reset[0], original[0]);
    assert_eq!(reset[1].value.as_vec3(), [320.0, 180.0, -720.0]);
    assert_eq!(prop(&s, camera, "cameraOptions/zoom").as_f64(), 720.0);
    assert!(prop(&s, camera, "cameraOptions/dof").as_bool());
    assert!(s.undo());
    assert_eq!(keys(&s), original);

    s.execute("layer.setSwitch", json!({"layers": [camera], "switch": "locked", "value": true})).unwrap();
    assert!(s.execute("layer.resetCameraPose", json!({"layer": camera})).is_err());
    assert_eq!(keys(&s), original);
}

#[test]
fn reset_camera_pose_uses_the_rendered_zoom_and_comp_space_under_a_parent() {
    use effectcraft_geom::vec3;
    use effectcraft_keyframe::Value;
    use effectcraft_project::{Layer, LayerId, Property};
    use effectcraft_render::{EvalCtx, ExprHost, three_d::camera};

    struct DoubleZoom;
    impl ExprHost for DoubleZoom {
        fn eval(&self, _: &EvalCtx, _: &Layer, p: &Property, value: &Value) -> Result<Value, String> {
            assert_eq!(p.match_id, "zoom");
            Ok(Value::Scalar(value.as_f64() * 2.0))
        }
    }

    for kind in ["oneNode", "twoNode"] {
        let mut s = session();
        s.expr = Some(std::sync::Arc::new(DoubleZoom));
        let parent = s.execute("layer.newNull", json!({})).unwrap()["layer"].as_u64().unwrap();
        s.execute("layer.setSwitch", json!({"layer": parent, "switch": "threeD", "value": true})).unwrap();
        for (path, value) in
            [("transform/position", json!([100, 50, 30])), ("transform/orientation", json!([25, 30, 45])), ("transform/scale", json!([140, 80, 110]))]
        {
            s.execute("prop.set", json!({"layer": parent, "path": path, "value": value})).unwrap();
        }
        let cam = s.execute("layer.newCamera", json!({"type": kind, "zoom": 720})).unwrap()["layer"].as_u64().unwrap();
        s.execute("layer.setParent", json!({"layers": [cam], "parent": parent, "compensate": false})).unwrap();
        s.execute("prop.setExpression", json!({"layer": cam, "path": "cameraOptions/zoom", "expression": "value * 2"})).unwrap();
        s.execute_checked("layer.resetCameraPose", json!({"layer": cam})).unwrap();
        let comp_id = s.active_comp_id().unwrap();
        let comp = s.active_comp().unwrap();
        let ctx = crate::cmd::expr_tools::eval_ctx(&s, comp_id, comp, s.time());
        let camera_layer = comp.layer(LayerId(cam)).unwrap();
        let reset = camera::layer_camera(&ctx, camera_layer);
        assert_eq!(reset.zoom, 1440.0);
        assert!((reset.eye - vec3(320.0, 180.0, -1440.0)).length() < 1e-6, "{kind}: {:?}", reset.eye);
        assert!((reset.forward() - vec3(0.0, 0.0, 1.0)).length() < 1e-6);
        assert!((reset.down() - vec3(0.0, 1.0, 0.0)).length() < 1e-6);
        assert_eq!(camera::is_two_node(camera_layer), kind == "twoNode");
    }
}

#[test]
fn new_light_and_change_type() {
    let mut s = session();
    let id = s
        .execute(
            "layer.newLight",
            json!({"kind": "Spot", "intensity": 150, "color": [1, 0.5, 0.25], "coneAngle": 60, "castsShadows": true, "falloff": "Smooth"}),
        )
        .unwrap()["layer"]
        .as_u64()
        .unwrap();
    s.execute("layer.lightSettings", json!({"layer": id, "kind": "Point"})).unwrap();
    let l = s.active_comp().unwrap().layers[0].clone();
    assert_eq!(l.source, LayerSource::Light { kind: LightKind::Point });
    assert!(l.props.prop("lightOptions/coneAngle").is_none());
    assert_eq!(prop(&s, id, "lightOptions/intensity").as_f64(), 150.0, "shared values carry over");
    s.undo();
    let l = s.active_comp().unwrap().layers[0].clone();
    assert_eq!(l.source, LayerSource::Light { kind: LightKind::Spot });
    assert!(s.execute("layer.newLight", json!({"kind": "Laser"})).is_err());
}

/// The Environment light is listed in `layer.newLight`'s help and in the kind errors, and takes
/// its equirectangular source as a layer id (#261).
#[test]
fn environment_light_is_listed_and_takes_a_source_layer() {
    let mut s = session();
    let spec = crate::command_specs().iter().find(|c| c.id == "layer.newLight").unwrap();
    assert!(spec.params.contains("lightOptions/source"), "{}", spec.params);
    let e = s.execute("layer.newLight", json!({"kind": "Laser"})).unwrap_err().to_string();
    let point = s.execute("layer.newLight", json!({"kind": "Point"})).unwrap()["layer"].as_u64().unwrap();
    let e2 = s.execute("layer.lightSettings", json!({"layer": point, "kind": "Laser"})).unwrap_err().to_string();
    for k in LightKind::ALL {
        assert!(spec.params.contains(k.label()), "help lists {}: {}", k.label(), spec.params);
        assert!(e.contains(k.label()) && e2.contains(k.label()), "{e} / {e2}");
    }
    let sky = s.execute("layer.newSolid", json!({"width": 256, "height": 128, "name": "Sky"})).unwrap()["layer"].as_u64().unwrap();
    let env = s.execute("layer.newLight", json!({"kind": "Environment", "name": "Env"})).unwrap()["layer"].as_u64().unwrap();
    let source = s.active_comp().unwrap().layer(effectcraft_project::LayerId(env)).unwrap().source.clone();
    assert_eq!(source, LayerSource::Light { kind: LightKind::Environment });
    assert_eq!(prop(&s, env, "lightOptions/source").as_layer(), None, "empty: the comp's Environment Layer");
    s.execute("prop.set", json!({"layer": env, "path": "lightOptions/source", "value": sky})).unwrap();
    assert_eq!(prop(&s, env, "lightOptions/source").as_layer(), Some(sky));
    s.undo();
    assert_eq!(prop(&s, env, "lightOptions/source").as_layer(), None);
}

/// Deleting the layer a Source points at leaves no dangling id: "None" means the comp's
/// Environment Layer, and a dead id rendered as nothing at all (#2153).
#[test]
fn deleting_a_source_layer_clears_the_reference() {
    let mut s = session();
    let sky = s.execute("layer.newSolid", json!({"width": 256, "height": 128, "name": "Sky"})).unwrap()["layer"].as_u64().unwrap();
    let env = s.execute("layer.newLight", json!({"kind": "Environment", "name": "Env"})).unwrap()["layer"].as_u64().unwrap();
    s.execute("prop.set", json!({"layer": env, "path": "lightOptions/source", "value": sky})).unwrap();
    assert_eq!(prop(&s, env, "lightOptions/source").as_layer(), Some(sky));
    s.execute("edit.clear", json!({"layers": [sky]})).unwrap();
    assert_eq!(prop(&s, env, "lightOptions/source").as_layer(), None, "the reference goes with the layer");
    // One history step with the delete, so undo brings both back.
    s.undo();
    assert_eq!(prop(&s, env, "lightOptions/source").as_layer(), Some(sky));
    assert!(s.active_comp().unwrap().layer(effectcraft_project::LayerId(sky)).is_some());
}

/// #2436: only the Advanced 3D renderer lights with Environment lights, and new comps are
/// Classic 3D, so one had no visible effect. Adding one (or changing a light into one) switches
/// the comp to Advanced 3D (in the same undo step, with a toast), as After Effects does.
#[test]
fn environment_lights_switch_classic_comps_to_advanced_3d() {
    let toasts = |s: &mut Session| -> Vec<String> {
        s.drain_events().into_iter().filter_map(|e| if let crate::Event::Toast { message, .. } = e { Some(message) } else { None }).collect()
    };
    let mut s = session();
    let text = s.execute("layer.newText", json!({"text": "Hi"})).unwrap()["layer"].as_u64().unwrap();
    assert_eq!(s.active_comp().unwrap().renderer, Renderer::Classic3D);
    toasts(&mut s);
    let r = s.execute("layer.newLight", json!({"kind": "Environment"})).unwrap();
    assert_eq!(r["advanced3d"], true);
    assert_eq!(s.active_comp().unwrap().renderer, Renderer::Advanced3D);
    // As with Composition Settings: the text layer gets Geometry Options.
    assert!(s.active_comp().unwrap().layer(effectcraft_project::LayerId(text)).unwrap().props.sub("geometryOptions").is_some());
    assert!(toasts(&mut s).iter().any(|m| m.contains("Advanced 3D")));
    // A second Environment light leaves the comp (and the user) alone.
    s.execute("layer.newLight", json!({"kind": "Environment"})).unwrap();
    assert!(toasts(&mut s).is_empty());
    // Undoing the creations takes the lights and the switch back together.
    s.undo();
    s.undo();
    assert_eq!(s.active_comp().unwrap().renderer, Renderer::Classic3D);
    assert_eq!(layer_count(&s), 1);
    // Changing a light to Environment switches too, and undoes with the type.
    let spot = s.execute("layer.newLight", json!({"kind": "Spot"})).unwrap()["layer"].as_u64().unwrap();
    assert_eq!(s.active_comp().unwrap().renderer, Renderer::Classic3D);
    s.execute("layer.lightSettings", json!({"layer": spot, "kind": "Environment"})).unwrap();
    assert_eq!(s.active_comp().unwrap().renderer, Renderer::Advanced3D);
    s.undo();
    assert_eq!(s.active_comp().unwrap().renderer, Renderer::Classic3D);
    assert_eq!(s.active_comp().unwrap().layer(effectcraft_project::LayerId(spot)).unwrap().source, LayerSource::Light { kind: LightKind::Spot });
    // Other light types never switch it.
    s.execute("layer.newLight", json!({"kind": "Point"})).unwrap();
    assert_eq!(s.active_comp().unwrap().renderer, Renderer::Classic3D);
    // Switching back to Classic 3D with an Environment light in the comp explains itself.
    let env = s.execute("layer.newLight", json!({"kind": "Environment"})).unwrap()["layer"].as_u64().unwrap();
    toasts(&mut s);
    s.execute("comp.renderer", json!({"renderer": "classic3d"})).unwrap();
    assert!(toasts(&mut s).iter().any(|m| m.contains("Environment light")), "the Classic 3D limit is explained");
    // Editing that Environment light (no type change) leaves the renderer the user chose.
    s.execute("layer.lightSettings", json!({"layer": env, "intensity": 80})).unwrap();
    assert_eq!(s.active_comp().unwrap().renderer, Renderer::Classic3D, "an ordinary edit doesn't re-switch");
    assert!(toasts(&mut s).is_empty(), "and doesn't toast either");
}

#[test]
fn environment_light_takes_shadow_options_but_no_falloff() {
    let mut s = session();
    let env = s.execute("layer.newLight", json!({"kind": "Environment", "castsShadows": true, "shadowDarkness": 60, "shadowDiffusion": 12})).unwrap()["layer"]
        .as_u64()
        .unwrap();
    assert!(
        s.active_comp().unwrap().layer(effectcraft_project::LayerId(env)).unwrap().props.prop("lightOptions/falloff").is_none(),
        "an environment light has no Falloff"
    );
    s.execute("layer.lightSettings", json!({"layer": env, "kind": "Spot", "coneAngle": 70})).unwrap();
    assert!(prop(&s, env, "lightOptions/castsShadows").as_bool());
    assert_eq!(prop(&s, env, "lightOptions/shadowDarkness").as_f64(), 60.0);
    assert_eq!(prop(&s, env, "lightOptions/coneAngle").as_f64(), 70.0);
    s.execute("layer.lightSettings", json!({"layer": env, "kind": "Environment"})).unwrap();
    assert!(prop(&s, env, "lightOptions/castsShadows").as_bool());
    assert_eq!(prop(&s, env, "lightOptions/source").as_layer(), None, "back to Environment: it has a Source again");
    s.undo();
    assert!(
        s.active_comp().unwrap().layer(effectcraft_project::LayerId(env)).unwrap().props.prop("lightOptions/coneAngle").is_some(),
        "back to Spot: it has a Cone Angle again"
    );
}

#[test]
fn three_d_switch_undo_redo() {
    let mut s = session();
    let id = s.execute("layer.newSolid", json!({"width": 100, "height": 100})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.setSwitch", json!({"layer": id, "switch": "threeD", "value": true})).unwrap();
    s.execute("prop.set", json!({"layer": id, "path": "transform/position", "value": [10, 20, 300]})).unwrap();
    s.execute("prop.set", json!({"layer": id, "path": "transform/rotationX", "value": 45})).unwrap();
    s.execute("layer.setSwitch", json!({"layer": id, "switch": "threeD", "value": false})).unwrap();
    assert_eq!(prop(&s, id, "transform/position").as_vec3(), [10.0, 20.0, 0.0]);
    assert_eq!(prop(&s, id, "transform/rotationX").as_f64(), 0.0);
    s.undo();
    assert_eq!(prop(&s, id, "transform/position").as_vec3(), [10.0, 20.0, 300.0]);
}

#[test]
fn draft_3d_turns_off_lighting() {
    let mut s = session();
    let cid = s.active_comp_id().unwrap();
    let id = s.execute("layer.newSolid", json!({"width": 640, "height": 360, "color": [1, 1, 1]})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.setSwitch", json!({"layer": id, "switch": "threeD", "value": true})).unwrap();
    s.execute("layer.newLight", json!({"kind": "Point", "intensity": 50, "position": [320, 180, -400]})).unwrap();
    let px = |s: &Session| s.render(cid, s.time(), effectcraft_render::RenderOpts::default()).get(320, 180)[0];
    assert!(px(&s) < 0.5);
    s.execute("comp.setSwitch", json!({"switch": "draft3d", "value": true})).unwrap();
    assert!((px(&s) - 1.0).abs() < 1e-5);
}

#[test]
fn views_switch_and_override_camera() {
    let mut s = session();
    let cid = s.active_comp_id().unwrap();
    let id = s.execute("layer.newSolid", json!({"width": 100, "height": 100})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.setSwitch", json!({"layer": id, "switch": "threeD", "value": true})).unwrap();
    assert!(s.view_camera(cid).is_none());
    s.execute("view.3d.top", json!({})).unwrap();
    let cam = s.view_camera(cid).unwrap();
    assert!(cam.ortho);
    assert!((cam.forward().y - 1.0).abs() < 1e-9);
    s.execute("view.set3DView", json!({"view": "Custom View 2"})).unwrap();
    assert!(!s.view_camera(cid).unwrap().ortho);
    s.execute("view.3d.last", json!({})).unwrap();
    assert_eq!(s.state.views3d[&cid].current, View3D::Top);
    // Orbit a custom view: edits the view camera, not the project.
    s.execute("view.3d.custom1", json!({})).unwrap();
    let rev = s.revision;
    let before = s.view_camera(cid).unwrap().eye;
    s.execute("camera.orbit", json!({"yaw": 20})).unwrap();
    assert!((s.view_camera(cid).unwrap().eye - before).length() > 1.0);
    assert_eq!(s.revision, rev);
    s.execute("view.reset3DView", json!({})).unwrap();
    assert!((s.view_camera(cid).unwrap().eye - before).length() < 1e-9);
    s.execute("view.3d.activeCamera", json!({})).unwrap();
    assert!(s.view_camera(cid).is_none());
    let q = s.execute("view.get3D", json!({})).unwrap();
    assert_eq!(q["view"], "activeCamera");
    assert!(s.execute("view.set3DView", json!({"view": "sideways"})).is_err());
}

/// #3273: the 3D View menus list the comp's camera layers by name under Active Camera, and
/// picking one looks through that camera (and the camera tools edit it) instead of the topmost one.
#[test]
fn camera_layers_are_listed_and_picked_by_name() {
    let mut s = session();
    let solid = s.execute("layer.newSolid", json!({"width": 100, "height": 100})).unwrap()["layer"].as_u64().unwrap();
    let mut camera = |name: &str, at: [i32; 3]| {
        let p = json!({"name": name, "position": at, "poi": [at[0], at[1], 0]});
        s.execute("layer.newCamera", p).unwrap()["layer"].as_u64().unwrap()
    };
    let wide = camera("Wide", [100, 100, -500]);
    let tele = camera("Tele", [300, 200, -800]);
    let cid = s.active_comp_id().unwrap();
    // Active Camera, then the cameras by name (top of the stack first), then the other views.
    let rows = effectcraft_render::three_d::view_choices(s.active_comp().unwrap());
    let cameras: Vec<_> = rows.iter().map(|c| c.camera.as_ref().map(|(_, n)| n.as_str())).collect();
    assert_eq!(cameras[..3], [None, Some("Tele"), Some("Wide")]);
    assert_eq!(rows.len(), View3D::ALL.len() + 2);
    let (menu, _) = crate::menus::dynamic(&s, "view3dCameras", &Default::default());
    assert_eq!(menu.iter().map(|e| e.label.as_str()).collect::<Vec<_>>(), ["Tele", "Wide"]);
    // The topmost camera is the active one, so it needs no override.
    assert!(s.view_camera(cid).is_none());
    // The menu entry of the lower camera looks through it.
    s.execute(&menu[1].command, menu[1].params.clone()).unwrap();
    assert!((s.view_camera(cid).unwrap().eye - effectcraft_geom::vec3(100.0, 100.0, -500.0)).length() < 1e-6);
    assert_eq!(s.execute("view.get3D", json!({})).unwrap()["label"], "Wide");
    // The camera tools edit the camera the view looks through.
    let (wide_pos, tele_pos) = (prop(&s, wide, "transform/position").as_vec3(), prop(&s, tele, "transform/position").as_vec3());
    s.execute("camera.orbit", json!({"yaw": 20})).unwrap();
    assert_ne!(prop(&s, wide, "transform/position").as_vec3(), wide_pos);
    assert_eq!(prop(&s, tele, "transform/position").as_vec3(), tele_pos);
    // A pane of a multi-view layout picks its own camera.
    // (pane 1 is the first position, top-left)
    s.execute("view.setPaneView", json!({"pane": 1, "view": "activeCamera", "layer": "Wide"})).unwrap();
    let comp = s.active_comp().unwrap();
    let views = &s.state.views3d[&cid];
    assert_eq!(views.through_camera(comp, s.time_of(cid), 0).map(|l| l.id.0), Some(wide));
    // A picked camera that is deleted falls back to the active camera.
    s.execute("view.set3DView", json!({"view": "activeCamera", "layer": "Wide"})).unwrap();
    s.execute("edit.clear", json!({"layers": [wide]})).unwrap();
    assert!(s.view_camera(cid).is_none());
    let q = s.execute("view.get3D", json!({})).unwrap();
    assert_eq!(q["label"], "Active Camera");
    let rows = effectcraft_render::three_d::view_choices(s.active_comp().unwrap());
    let main = s.state.views3d[&cid].active();
    assert!(s.state.views3d[&cid].is_chosen(s.active_comp().unwrap(), main, &rows[0]));
    // Active Camera goes back to the topmost camera; `layer` names cameras only, for Active Camera.
    s.execute("view.3d.activeCamera", json!({})).unwrap();
    assert!(s.view_camera(cid).is_none());
    assert!(s.execute("view.set3DView", json!({"view": "activeCamera", "layer": solid})).is_err());
    assert!(s.execute("view.set3DView", json!({"view": "front", "layer": wide})).is_err());
}

/// #3273: a camera named by `layer` is found even when a layer of another kind above it has the
/// same name.
#[test]
fn a_camera_name_is_not_hidden_by_another_kind_of_layer() {
    let mut s = session();
    let wide = s.execute("layer.newCamera", json!({"name": "Wide"})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.newCamera", json!({"name": "Tele"})).unwrap();
    let solid = s.execute("layer.newSolid", json!({"name": "Wide", "width": 100, "height": 100})).unwrap()["layer"].as_u64().unwrap();
    let cid = s.active_comp_id().unwrap();
    let comp = s.active_comp().unwrap();
    assert!(comp.layers.iter().position(|l| l.id.0 == solid) < comp.layers.iter().position(|l| l.id.0 == wide), "the solid is above the camera");
    s.execute("view.set3DView", json!({"view": "activeCamera", "layer": "Wide"})).unwrap();
    let comp = s.active_comp().unwrap();
    let main = s.state.views3d[&cid].active();
    assert_eq!(s.state.views3d[&cid].through_camera(comp, s.time_of(cid), main).map(|l| l.id.0), Some(wide));
    // The camera tools take a camera by name the same way.
    let before = prop(&s, wide, "transform/position").as_vec3();
    s.execute("camera.orbit", json!({"yaw": 20, "layer": "Wide"})).unwrap();
    assert_ne!(prop(&s, wide, "transform/position").as_vec3(), before);
    // A name only a solid has is still no camera.
    assert!(s.execute("view.set3DView", json!({"view": "activeCamera", "layer": solid})).is_err());
}

/// #3273: a locked viewer split off a main view that looks through a picked camera keeps that
/// camera; one split from another view, or from the active camera, has none.
#[test]
fn a_locked_viewer_keeps_the_picked_camera() {
    let mut s = session();
    let wide = s.execute("layer.newCamera", json!({"name": "Wide"})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.newCamera", json!({"name": "Tele"})).unwrap();
    s.execute("view.set3DView", json!({"view": "activeCamera", "layer": "Wide"})).unwrap();
    let r = s.execute("view.splitLockedViewer", json!({})).unwrap();
    assert_eq!(r["camera"], wide);
    assert_eq!(s.state.locked_viewer.unwrap().camera.map(|l| l.0), Some(wide));
    s.execute("view.set3DView", json!({"view": "custom1"})).unwrap();
    s.execute("view.splitLockedViewer", json!({})).unwrap();
    assert_eq!(s.state.locked_viewer.unwrap().camera, None);
    s.execute("view.3d.activeCamera", json!({})).unwrap();
    s.execute("view.splitLockedViewer", json!({})).unwrap();
    assert_eq!(s.state.locked_viewer.unwrap().camera, None);
}

/// #3273: frames of other times look through a picked camera as it is at their own time: the
/// renderer evaluates the camera layer per frame, not once at the playhead.
#[test]
fn a_picked_camera_is_evaluated_at_each_frames_own_time() {
    let mut s = session();
    let solid = s.execute("layer.newSolid", json!({"width": 100, "height": 100, "color": [1, 1, 1]})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.setSwitch", json!({"layer": solid, "switch": "threeD", "value": true})).unwrap();
    let wide = s.execute("layer.newCamera", json!({"name": "Wide", "position": [320, 180, -500], "poi": [320, 180, 0]})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.newCamera", json!({"name": "Tele", "position": [320, 180, -800], "poi": [320, 180, 0]})).unwrap();
    // Wide backs away over the first second.
    for (time, z) in [(0.0, -500), (1.0, -5000)] {
        s.execute("prop.addKey", json!({"layer": wide, "path": "transform/position", "time": time, "value": [320, 180, z]})).unwrap();
    }
    let cid = s.active_comp_id().unwrap();
    s.execute("view.set3DView", json!({"view": "activeCamera", "layer": "Wide"})).unwrap();
    assert_eq!(s.view_camera_layer(cid).map(|l| l.0), Some(wide));
    let (t0, t1) = (effectcraft_time::Tick::ZERO, effectcraft_time::Tick::from_seconds_f64(1.0));
    // A pixel left of the solid's far-away image, inside its near one.
    let covered = |t, opts| s.render(cid, t, opts).get(340, 180)[0] > 0.5;
    let picked = effectcraft_render::RenderOpts { camera: s.view_camera_layer(cid), ..Default::default() };
    assert!(covered(t0, picked), "near the solid at the first frame");
    assert!(!covered(t1, picked), "far from the solid at the last frame");
    // The camera as it is at the playhead, used for a frame of another time, would show the first frame's picture.
    let at_playhead = effectcraft_render::RenderOpts { view: s.view_camera(cid), ..Default::default() };
    assert!(covered(t1, at_playhead));
}

/// #3273: undoing a picked camera's creation lets go of the pick, so the next camera, which gets
/// the same layer id, is not looked through as if it had been picked; and a history jump to the
/// other branch, where that id is the first camera again, lets go of the second one's pick.
#[test]
fn undoing_a_picked_camera_lets_go_of_the_pick() {
    let mut s = session();
    let picked = s.execute("layer.newCamera", json!({"name": "Wide"})).unwrap()["layer"].as_u64().unwrap();
    let wide_state = s.current_state_id();
    s.execute("view.set3DView", json!({"view": "activeCamera", "layer": "Wide"})).unwrap();
    assert_eq!(s.execute("view.get3D", json!({})).unwrap()["label"], "Wide");
    assert!(s.undo());
    let next = s.execute("layer.newCamera", json!({"name": "Tele"})).unwrap()["layer"].as_u64().unwrap();
    assert_eq!(next, picked, "the new camera reuses the undone one's id");
    assert_eq!(s.execute("view.get3D", json!({})).unwrap()["label"], "Active Camera");
    s.execute("view.set3DView", json!({"view": "activeCamera", "layer": "Tele"})).unwrap();
    assert!(s.goto_history(&wide_state));
    assert_eq!(s.execute("view.get3D", json!({})).unwrap()["label"], "Active Camera");
}

/// #3273: Create Camera from 3D View switches back to Active Camera looking through the new
/// camera, even when the main view had picked another camera by name before and when an enabled
/// camera sits above the selected layer, where the new camera is inserted.
#[test]
fn camera_from_view_looks_through_the_new_camera() {
    let mut s = session();
    s.execute("layer.newCamera", json!({"name": "Wide", "position": [100, 100, -500], "poi": [100, 100, 0]})).unwrap();
    let low = s.execute("layer.newSolid", json!({})).unwrap()["layer"].as_u64().unwrap();
    let tele = s.execute("layer.newCamera", json!({"name": "Tele", "position": [300, 200, -800], "poi": [300, 200, 0]})).unwrap()["layer"].as_u64().unwrap();
    let cid = s.active_comp_id().unwrap();
    s.execute("view.set3DView", json!({"view": "activeCamera", "layer": "Wide"})).unwrap();
    s.execute("view.3d.custom2", json!({})).unwrap();
    // The solid sits below Tele, so the new camera goes in between and Tele stays the comp's active camera.
    s.execute("layer.select", json!({"layers": [low]})).unwrap();
    let new = s.execute("camera.fromView", json!({})).unwrap()["layer"].as_u64().unwrap();
    let comp = s.active_comp().unwrap();
    let at = |name: &str| comp.layers.iter().position(|l| l.name == name).unwrap();
    assert!(at("Tele") < at("Camera 1"), "an enabled camera is above the new one");
    assert_eq!(comp.active_camera(s.time_of(cid)).map(|l| l.id.0), Some(tele));
    let views = &s.state.views3d[&cid];
    assert_eq!(views.through_camera(comp, s.time_of(cid), views.active()).map(|l| l.id.0), Some(new));
    assert_eq!(s.execute("view.get3D", json!({})).unwrap()["label"], "Camera 1");
}

/// `#1` is the first layer from the top, whatever a camera below it is called: a camera named
/// `#1` does not take the reference away from the layer at the top.
#[test]
fn a_camera_named_like_a_place_does_not_take_its_reference() {
    let mut s = session();
    let lower = s.execute("layer.newCamera", json!({"name": "#1"})).unwrap()["layer"].as_u64().unwrap();
    let top = s.execute("layer.newCamera", json!({"name": "Wide"})).unwrap()["layer"].as_u64().unwrap();
    assert_ne!(lower, top);
    let cid = s.active_comp_id().unwrap();
    s.execute("view.set3DView", json!({"view": "activeCamera", "layer": "#1"})).unwrap();
    let comp = s.active_comp().unwrap();
    let views = &s.state.views3d[&cid];
    assert_eq!(views.through_camera(comp, s.time_of(cid), views.active()).map(|l| l.id.0), Some(top));
}

/// Look At reads a camera that starts later than the comp's start at its layer time once and
/// writes it at the playhead: the position it reads back there is the one it aimed at.
#[test]
fn look_at_moves_a_delayed_camera_at_the_playhead() {
    let mut s = session();
    let solid = s.execute("layer.newSolid", json!({"width": 40, "height": 20})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.setSwitch", json!({"layer": solid, "switch": "threeD", "value": true})).unwrap();
    s.execute("layer.setTransform", json!({"layer": solid, "prop": "position", "value": [50, 60]})).unwrap();
    let cam = s.execute("layer.newCamera", json!({"name": "Cam", "position": [320, 180, -800], "poi": [320, 180, 0]})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.timing", json!({"layers": [cam], "start": 1.0})).unwrap();
    // Animated, so the look at writes keys: the two keys either side of the playhead are far from it.
    for path in ["transform/position", "transform/poi"] {
        for time in [0.0, 1.9] {
            let value = if path == "transform/poi" { json!([320, 180, 0]) } else { json!([320, 180, -800]) };
            s.execute("prop.addKey", json!({"layer": cam, "path": path, "time": time, "value": value})).unwrap();
        }
    }
    let cid = s.active_comp_id().unwrap();
    let t = effectcraft_time::Tick::from_seconds_f64(1.5);
    s.state.times.insert(cid, t);
    s.execute("view.3d.activeCamera", json!({})).unwrap();
    s.execute("layer.select", json!({"layers": [solid]})).unwrap();
    let r = s.execute("view.lookAtSelected", json!({})).unwrap();
    let eye: Vec<f64> = r["position"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect();
    let layer = s.active_comp().unwrap().layer(effectcraft_project::LayerId(cam)).unwrap();
    let read = layer.props.prop("transform/position").unwrap().value_at(layer.layer_time(t)).as_vec3();
    for (got, want) in read.iter().zip(&eye) {
        assert!((got - want).abs() < 1e-6, "the camera reads {read:?} at the playhead, Look At aimed it at {eye:?}");
    }
}

/// Undoing the creation of a locked viewer's camera lets go of it and keeps the locked viewer; the
/// next camera, which takes the undone one's layer id, is not the one the viewer was split with.
#[test]
fn undoing_a_locked_viewers_camera_lets_go_of_it() {
    let mut s = session();
    let picked = s.execute("layer.newCamera", json!({"name": "Wide"})).unwrap()["layer"].as_u64().unwrap();
    s.execute("view.set3DView", json!({"view": "activeCamera", "layer": "Wide"})).unwrap();
    s.execute("view.splitLockedViewer", json!({})).unwrap();
    assert_eq!(s.state.locked_viewer.unwrap().camera.map(|l| l.0), Some(picked));
    assert!(s.undo());
    let locked = s.state.locked_viewer.expect("the locked viewer stays open");
    assert_eq!(locked.camera, None);
    let next = s.execute("layer.newCamera", json!({"name": "Tele"})).unwrap()["layer"].as_u64().unwrap();
    assert_eq!(next, picked, "the new camera reuses the undone one's id");
    assert_eq!(s.state.locked_viewer.unwrap().camera, None);
}

/// Assign Shortcut to 3D View names the picked camera and refuses to bind the main view's Active
/// Camera (which would let go of the pick) until the pick is let go of.
#[test]
fn assign_refuses_while_the_main_view_looks_through_a_picked_camera() {
    let mut s = session();
    s.execute("layer.newCamera", json!({"name": "Wide"})).unwrap();
    s.execute("view.set3DView", json!({"view": "activeCamera", "layer": "Wide"})).unwrap();
    let label = crate::menus::submenu_label(&s, "Assign Shortcut to 3D View", &Default::default());
    assert_eq!(label, "Assign Shortcut to “Wide”");
    assert!(s.execute("view.assign3dShortcut", json!({"slot": "F10"})).is_err());
    s.execute("view.3d.activeCamera", json!({})).unwrap();
    let label = crate::menus::submenu_label(&s, "Assign Shortcut to 3D View", &Default::default());
    assert_eq!(label, "Assign Shortcut to “Active Camera”");
    assert!(s.execute("view.assign3dShortcut", json!({"slot": "F10"})).is_ok());
}

#[test]
fn camera_tools_edit_active_camera_with_undo() {
    let mut s = session();
    // No camera layer: the tools explain what is needed.
    assert!(s.execute("camera.orbit", json!({"yaw": 10})).is_err());
    let id = s.execute("layer.newCamera", json!({})).unwrap()["layer"].as_u64().unwrap();
    let p0 = prop(&s, id, "transform/position").as_vec3();
    let poi = prop(&s, id, "transform/poi").as_vec3();
    let dist = |a: [f64; 3], b: [f64; 3]| ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt();
    // A drag = several merged steps → one undo.
    let undo_len = s.history.undo.len();
    for _ in 0..5 {
        s.execute("camera.orbit", json!({"yaw": 6, "pitch": -2, "merge": "drag-1"})).unwrap();
    }
    assert_eq!(s.history.undo.len(), undo_len + 1);
    let p1 = prop(&s, id, "transform/position").as_vec3();
    assert!((dist(p1, poi) - dist(p0, poi)).abs() < 1e-6, "orbit keeps the distance to the POI");
    assert!(dist(p1, p0) > 10.0);
    s.execute("camera.pan", json!({"dx": 50, "dy": 0})).unwrap();
    let poi2 = prop(&s, id, "transform/poi").as_vec3();
    assert!(dist(poi2, poi) > 1.0, "pan moves the POI too");
    s.execute("camera.dolly", json!({"amount": 100})).unwrap();
    s.undo();
    s.undo();
    s.undo();
    assert_eq!(prop(&s, id, "transform/position").as_vec3(), p0);
    // One-node cameras orbit by re-orienting.
    s.execute("layer.cameraSettings", json!({"layer": id, "type": "oneNode"})).unwrap();
    s.execute("camera.orbit", json!({"yaw": 30})).unwrap();
    let o = prop(&s, id, "transform/orientation").as_vec3();
    assert!(o[1].abs() > 1.0, "{o:?}");
}

/// Returns the Euclidean distance between two 3D points.
fn dist3(a: [f64; 3], b: [f64; 3]) -> f64 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

/// Reads a JSON array of three numbers as a point; panics on anything else.
fn arr3(v: &serde_json::Value) -> [f64; 3] {
    let a = v.as_array().unwrap_or_else(|| panic!("not a point: {v}"));
    [a[0].as_f64().unwrap(), a[1].as_f64().unwrap(), a[2].as_f64().unwrap()]
}

/// Orbit Around Scene (#2586) turns a 3D view about the centre of the comp's 3D layers, not
/// about the view's point of interest.
#[test]
fn orbit_around_scene_turns_the_view_about_the_layers_centre() {
    let mut s = session();
    let cid = s.active_comp_id().unwrap();
    let id = s.execute("layer.newSolid", json!({"width": 100, "height": 100})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.setSwitch", json!({"layer": id, "switch": "threeD", "value": true})).unwrap();
    s.execute("prop.set", json!({"layer": id, "path": "transform/position", "value": [500, 100, 300]})).unwrap();
    s.execute("view.3d.custom1", json!({})).unwrap();
    let cam0 = s.state.views3d[&cid].cam(View3D::Custom1, 640.0, 360.0);
    let r = s.execute("camera.orbit", json!({"yaw": 25, "mode": "aroundScene"})).unwrap();
    let pivot = arr3(&r["pivot"]);
    assert!(dist3(pivot, [500.0, 100.0, 300.0]) < 1e-6, "{pivot:?}");
    let cam1 = s.state.views3d[&cid].cam(View3D::Custom1, 640.0, 360.0);
    assert!(dist3(cam1.poi, cam0.poi) > 1.0, "the point of interest goes round the scene too");
    assert!((dist3(cam1.eye, pivot) - dist3(cam0.eye, pivot)).abs() < 1e-6);
    // Around Camera POI (the default; the old mode name still works) keeps the point of interest.
    s.execute("camera.orbit", json!({"yaw": 25, "mode": "aroundCameraTarget"})).unwrap();
    assert!(dist3(s.state.views3d[&cid].cam(View3D::Custom1, 640.0, 360.0).poi, cam1.poi) < 1e-9);
    assert!(s.execute("camera.orbit", json!({"yaw": 5, "mode": "sideways"})).is_err());
    assert!(s.execute("camera.pan", json!({"dx": 5, "mode": "aroundScene"})).is_err(), "Pan has no scene variant");
}

/// The cursor variants on a camera layer pick the point under the cursor on a 3D layer;
/// Dolly to Cursor and Dolly to Camera POI stop short of their point (#2586).
#[test]
fn cursor_and_target_camera_tools_on_a_camera_layer() {
    let mut s = session();
    let id = s.execute("layer.newSolid", json!({"width": 640, "height": 360})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.setSwitch", json!({"layer": id, "switch": "threeD", "value": true})).unwrap();
    let cam = s.execute("layer.newCamera", json!({})).unwrap()["layer"].as_u64().unwrap();
    let poi0 = prop(&s, cam, "transform/poi").as_vec3();
    // The cursor off centre picks a point on the solid (z = 0), not the point of interest.
    let r = s.execute("camera.pan", json!({"dx": 0, "dy": 0, "mode": "underCursor", "cursor": [100, 60]})).unwrap();
    let pivot = arr3(&r["pivot"]);
    assert!(pivot[2].abs() < 1e-6, "{pivot:?}");
    assert!(dist3(pivot, poi0) > 50.0, "{pivot:?}");
    // Dolly to Cursor: a long dolly ends just short of the point, with the aim kept.
    let aim0 = {
        let (p, q) = (prop(&s, cam, "transform/position").as_vec3(), prop(&s, cam, "transform/poi").as_vec3());
        [q[0] - p[0], q[1] - p[1], q[2] - p[2]]
    };
    s.execute("camera.dolly", json!({"amount": 1.0e7, "mode": "toCursor", "point": pivot})).unwrap();
    let (p1, q1) = (prop(&s, cam, "transform/position").as_vec3(), prop(&s, cam, "transform/poi").as_vec3());
    assert!((dist3(p1, pivot) - 1.0).abs() < 1e-6, "{p1:?}");
    assert!(dist3([q1[0] - p1[0], q1[1] - p1[1], q1[2] - p1[2]], aim0) < 1e-6);
    s.undo();
    // Dolly to Camera POI: the point of interest stays and the camera stops 1 px from it.
    s.execute("camera.dolly", json!({"amount": 1.0e7, "mode": "toCameraTarget"})).unwrap();
    assert_eq!(prop(&s, cam, "transform/poi").as_vec3(), poi0);
    assert!((dist3(prop(&s, cam, "transform/position").as_vec3(), poi0) - 1.0).abs() < 1e-6);
    s.undo();
    // Orbit Around Cursor keeps both distances to the picked point.
    let p0 = prop(&s, cam, "transform/position").as_vec3();
    s.execute("camera.orbit", json!({"yaw": 20, "pitch": -5, "mode": "aroundCursor", "point": pivot})).unwrap();
    let p2 = prop(&s, cam, "transform/position").as_vec3();
    assert!((dist3(p2, pivot) - dist3(p0, pivot)).abs() < 1e-6);
    assert!(dist3(prop(&s, cam, "transform/poi").as_vec3(), poi0) > 1.0);
}

/// A camera parented to a moved and turned null: the tools pick their point in world space and
/// move the camera about it, converting into the camera's parent space (#2586).
#[test]
fn camera_tools_on_a_parented_camera_use_the_world_point() {
    let mut s = session();
    let id = s.execute("layer.newSolid", json!({"width": 100, "height": 100})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.setSwitch", json!({"layer": id, "switch": "threeD", "value": true})).unwrap();
    s.execute("prop.set", json!({"layer": id, "path": "transform/position", "value": [400, 120, 200]})).unwrap();
    let parent = s.execute("layer.newNull", json!({})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.setSwitch", json!({"layer": parent, "switch": "threeD", "value": true})).unwrap();
    s.execute("prop.set", json!({"layer": parent, "path": "transform/position", "value": [150, -60, 250]})).unwrap();
    s.execute("prop.set", json!({"layer": parent, "path": "transform/rotationY", "value": 30})).unwrap();
    s.execute("prop.set", json!({"layer": parent, "path": "transform/rotationX", "value": 15})).unwrap();
    let cam = s.execute("layer.newCamera", json!({})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.setParent", json!({"layers": [cam], "parent": parent})).unwrap();
    let world_eye = |s: &mut Session| arr3(&s.execute("view.get3D", json!({})).unwrap()["camera"]["eye"]);
    let e0 = world_eye(&mut s);
    let r = s.execute("camera.orbit", json!({"yaw": 25, "pitch": -10, "mode": "aroundScene"})).unwrap();
    let pivot = arr3(&r["pivot"]);
    assert!(dist3(pivot, [400.0, 120.0, 200.0]) < 1e-6, "the scene centre is a world point: {pivot:?}");
    let e1 = world_eye(&mut s);
    assert!(dist3(e1, e0) > 10.0);
    assert!((dist3(e1, pivot) - dist3(e0, pivot)).abs() < 1e-6, "{e0:?} → {e1:?} about {pivot:?}");
    s.undo();
    s.execute("camera.dolly", json!({"amount": 1.0e7, "mode": "toCursor", "point": pivot})).unwrap();
    assert!((dist3(world_eye(&mut s), pivot) - 1.0).abs() < 1e-6);
}

/// The comp's active camera as rendered (world space).
fn active_cam(s: &Session) -> effectcraft_render::three_d::CameraState {
    let cid = s.active_comp_id().unwrap();
    let comp = s.project.comp(cid).unwrap();
    let ctx = effectcraft_render::EvalCtx {
        project: &s.project,
        comp_id: cid,
        comp,
        time: s.time(),
        expr: s.expr.as_deref(),
        footage: None,
        property_overrides: &[],
        media_overrides: &[],
        reads: None,
    };
    effectcraft_render::three_d::camera::active_camera(&ctx)
}

fn solid3d(s: &mut Session, w: u32, h: u32, pos: [f64; 3]) -> u64 {
    let id = s.execute("layer.newSolid", json!({"width": w, "height": h})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.setSwitch", json!({"layer": id, "switch": "threeD", "value": true})).unwrap();
    s.execute("prop.set", json!({"layer": id, "path": "transform/position", "value": pos})).unwrap();
    id
}

/// Pan Under Cursor on a camera layer: the grabbed point, nearer than the point of interest,
/// follows the drag exactly (#2586).
#[test]
fn pan_under_cursor_moves_the_grabbed_point_by_the_drag() {
    let mut s = session();
    solid3d(&mut s, 640, 360, [320.0, 180.0, -300.0]);
    s.execute("layer.newCamera", json!({})).unwrap();
    let r = s.execute("camera.pan", json!({"dx": 0, "dy": 0, "mode": "underCursor", "cursor": [200, 100]})).unwrap();
    let pivot = arr3(&r["pivot"]);
    assert!((pivot[2] + 300.0).abs() < 1e-6, "on the nearer solid: {pivot:?}");
    let at = effectcraft_geom::Vec3::from(pivot);
    let before = active_cam(&s).project(640.0, 360.0, at).unwrap();
    s.execute("camera.pan", json!({"dx": 30, "dy": -12, "mode": "underCursor", "point": pivot})).unwrap();
    let after = active_cam(&s).project(640.0, 360.0, at).unwrap();
    assert!((after.x - before.x - 30.0).abs() < 1e-6 && (after.y - before.y + 12.0).abs() < 1e-6, "{before:?} → {after:?}");
}

/// The point under the cursor is on a visible 3D layer: guides, layers with Video off, nulls,
/// cameras and lights in front of it are not picked (#2586).
#[test]
fn the_point_under_the_cursor_skips_hidden_and_guide_layers() {
    let mut s = session();
    solid3d(&mut s, 640, 360, [320.0, 180.0, 0.0]);
    let guide = solid3d(&mut s, 640, 360, [320.0, 180.0, -200.0]);
    s.execute("layer.setSwitch", json!({"layer": guide, "switch": "guide", "value": true})).unwrap();
    let hidden = solid3d(&mut s, 640, 360, [320.0, 180.0, -300.0]);
    s.execute("layer.setSwitch", json!({"layer": hidden, "switch": "video", "value": false})).unwrap();
    let nul = s.execute("layer.newNull", json!({})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.setSwitch", json!({"layer": nul, "switch": "threeD", "value": true})).unwrap();
    s.execute("prop.set", json!({"layer": nul, "path": "transform/position", "value": [320, 180, -400]})).unwrap();
    s.execute("layer.newCamera", json!({})).unwrap();
    let r = s.execute("camera.orbit", json!({"yaw": 0, "mode": "aroundCursor", "cursor": [300, 170]})).unwrap();
    let pivot = arr3(&r["pivot"]);
    assert!(pivot[2].abs() < 1e-6, "the visible solid at z = 0: {pivot:?}");
    // The scene's centre counts only that solid too.
    let r = s.execute("camera.orbit", json!({"yaw": 0, "mode": "aroundScene"})).unwrap();
    assert!(dist3(arr3(&r["pivot"]), [320.0, 180.0, 0.0]) < 1e-6, "{}", r["pivot"]);
}

#[test]
fn the_camera_tool_pivot_respects_solo() {
    let mut s = session();
    let far = solid3d(&mut s, 640, 360, [320.0, 180.0, 0.0]);
    let near = solid3d(&mut s, 200, 200, [320.0, 180.0, -300.0]);
    s.execute("layer.newCamera", json!({})).unwrap();
    let r = s.execute("camera.orbit", json!({"yaw": 0, "mode": "aroundCursor", "cursor": [320, 180]})).unwrap();
    assert!((arr3(&r["pivot"])[2] + 300.0).abs() < 1e-6, "{}", r["pivot"]);
    s.execute("layer.setSwitch", json!({"layer": far, "switch": "solo", "value": true})).unwrap();
    assert_ne!(far, near);
    let (cmd, mode) = ("camera.orbit", "aroundCursor");
    let r = s.execute(cmd, json!({"yaw": 0, "dx": 0, "dy": 0, "amount": 0, "mode": mode, "cursor": [320, 180]})).unwrap();
    let pivot = arr3(&r["pivot"]);
    assert!(pivot[2].abs() < 1e-6, "{cmd}: the soloed plane's depth, not the hidden one's: {pivot:?}");
    let r = s.execute("camera.orbit", json!({"yaw": 0, "mode": "aroundScene"})).unwrap();
    assert!(dist3(arr3(&r["pivot"]), [320.0, 180.0, 0.0]) < 1e-6, "{}", r["pivot"]);
}

/// Orbit Around Scene without 3D layers turns about the comp's centre (#2586).
#[test]
fn orbit_around_scene_without_3d_layers_uses_the_comp_centre() {
    let mut s = session();
    s.execute("layer.newSolid", json!({"width": 100, "height": 100})).unwrap();
    s.execute("layer.newCamera", json!({})).unwrap();
    let r = s.execute("camera.orbit", json!({"yaw": 10, "mode": "aroundScene"})).unwrap();
    assert!(dist3(arr3(&r["pivot"]), [320.0, 180.0, 0.0]) < 1e-9, "{}", r["pivot"]);
}

/// A camera whose parent cannot be inverted (scale 0) works about its point of interest, stays
/// finite, and reports that point as the one used (#2586).
#[test]
fn a_parent_that_cannot_be_inverted_falls_back_to_the_point_of_interest() {
    let mut s = session();
    solid3d(&mut s, 100, 100, [400.0, 120.0, 200.0]);
    let parent = s.execute("layer.newNull", json!({})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.setSwitch", json!({"layer": parent, "switch": "threeD", "value": true})).unwrap();
    let cam = s.execute("layer.newCamera", json!({})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.setParent", json!({"layers": [cam], "parent": parent, "compensate": false})).unwrap();
    s.execute("prop.set", json!({"layer": parent, "path": "transform/scale", "value": [0, 0, 0]})).unwrap();
    let poi0 = prop(&s, cam, "transform/poi").as_vec3();
    // Through a scale-0 parent every point of the camera lands on the parent's position.
    let world_poi = prop(&s, parent, "transform/position").as_vec3();
    let r = s.execute("camera.orbit", json!({"yaw": 20, "pitch": -5, "mode": "aroundScene"})).unwrap();
    let pivot = arr3(&r["pivot"]);
    assert!(dist3(pivot, world_poi) < 1e-9, "the point of interest, not the scene's centre: {pivot:?}");
    assert_eq!(prop(&s, cam, "transform/poi").as_vec3(), poi0, "Orbit Around Camera POI keeps the point of interest");
    let pos = prop(&s, cam, "transform/position").as_vec3();
    assert!(pos.iter().all(|v| v.is_finite()), "{pos:?}");
    // Sent back as `point`, it falls back the same way.
    let r2 = s.execute("camera.orbit", json!({"yaw": 5, "mode": "aroundScene", "point": pivot})).unwrap();
    assert!(dist3(arr3(&r2["pivot"]), pivot) < 1e-9);
}

/// A one-node camera under a scale-0 parent: Pan Under Cursor and Dolly to Cursor work as their
/// Camera POI variants, and report the rig's point of interest through the parent, which is
/// where the parent puts every point (#2586).
#[test]
fn a_one_node_camera_under_a_scale_0_parent_pans_and_dollies_about_its_poi() {
    let setup = || {
        let mut s = session();
        solid3d(&mut s, 100, 100, [400.0, 120.0, 200.0]);
        let parent = s.execute("layer.newNull", json!({})).unwrap()["layer"].as_u64().unwrap();
        s.execute("layer.setSwitch", json!({"layer": parent, "switch": "threeD", "value": true})).unwrap();
        s.execute("prop.set", json!({"layer": parent, "path": "transform/position", "value": [100, 50, 30]})).unwrap();
        let cam = s.execute("layer.newCamera", json!({"type": "oneNode"})).unwrap()["layer"].as_u64().unwrap();
        s.execute("layer.setParent", json!({"layers": [cam], "parent": parent, "compensate": false})).unwrap();
        s.execute("prop.set", json!({"layer": parent, "path": "transform/scale", "value": [0, 0, 0]})).unwrap();
        (s, cam)
    };
    for (cmd, params, poi_mode) in [
        ("camera.pan", json!({"dx": 30, "dy": -12, "mode": "underCursor", "cursor": [200, 100]}), "cameraPoi"),
        ("camera.dolly", json!({"amount": 80, "mode": "toCursor", "cursor": [200, 100]}), "toCameraPoi"),
    ] {
        let (mut s, cam) = setup();
        let r = s.execute(cmd, params.clone()).unwrap();
        let pivot = arr3(&r["pivot"]);
        assert!(dist3(pivot, [100.0, 50.0, 30.0]) < 1e-9, "{cmd}: {pivot:?}");
        let moved = (prop(&s, cam, "transform/position").as_vec3(), prop(&s, cam, "transform/orientation").as_vec3());
        assert!(moved.0.iter().chain(moved.1.iter()).all(|v| v.is_finite()), "{cmd}: {moved:?}");
        let (mut t, cam_t) = setup();
        let mut poi_params = params;
        poi_params["mode"] = json!(poi_mode);
        t.execute(cmd, poi_params).unwrap();
        let want = (prop(&t, cam_t, "transform/position").as_vec3(), prop(&t, cam_t, "transform/orientation").as_vec3());
        assert!(dist3(moved.0, want.0) < 1e-9 && dist3(moved.1, want.1) < 1e-9, "{cmd}: {moved:?} vs {want:?}");
    }
}

#[test]
fn demo_has_3d_showcase() {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    let item = s.project.find_by_name(crate::demo::SHOWCASE_3D).unwrap();
    let cid = item.id;
    let img =
        s.render(cid, effectcraft_time::Tick::from_seconds_f64(4.0), effectcraft_render::RenderOpts { scale: 0.125, motion_blur: false, ..Default::default() });
    let lit = img.data.iter().filter(|p| p[3] > 0.99 && p[0] + p[1] + p[2] > 0.3).count();
    assert!(lit > 2_000, "{lit}");
}

/// #670: the views of the panes of a multi-view layout are chosen per pane, kept per comp, and
/// editor states saved before panes existed load with the default Top / Front / Right.
#[test]
fn layout_panes_choose_their_view() {
    use effectcraft_render::three_d::{View3D, Views3D};
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "C", "width": 640, "height": 360, "duration": 2})).unwrap();
    let cid = s.active_comp_id().unwrap();
    let r = s.execute("view.setPaneView", json!({"pane": 2, "view": "bottom"})).unwrap();
    assert_eq!(r["views"], json!(["activeCamera", "top", "bottom", "right"]));
    assert_eq!(s.state.views3d[&cid].current, View3D::ActiveCamera, "the main view is untouched");
    s.execute("view.setPaneView", json!({"pane": 0, "view": "custom1"})).unwrap();
    assert_eq!(s.state.views3d[&cid].current, View3D::Custom1);
    assert!(s.execute("view.setPaneView", json!({"pane": 4, "view": "top"})).is_err());
    assert!(s.execute("view.setPaneView", json!({"pane": 1, "view": "nope"})).is_err());
    let back: crate::EditorState = serde_json::from_value(serde_json::to_value(&s.state).unwrap()).unwrap();
    assert_eq!(back.views3d[&cid].pane(1), View3D::Bottom);
    let old: Views3D = serde_json::from_value(json!({"current": "Front"})).unwrap();
    assert_eq!((old.current, old.pane(0), old.pane(1), old.pane(2)), (View3D::Front, View3D::Top, View3D::Front, View3D::Right));
}

/// View `v`'s camera, as the viewer renders it.
fn view_cam(s: &Session, v: View3D) -> effectcraft_render::three_d::CameraState {
    let cid = s.active_comp_id().unwrap();
    s.state.views3d[&cid].cam(v, 640.0, 360.0).state()
}

/// Viewer navigation (`navigate: true`) never edits the camera layer: on the Active Camera view a
/// step moves Custom View 1 instead, which starts where the camera looks from, and adds no undo
/// step. Without a camera layer it starts from the default camera, where the toolbar tools refuse.
#[test]
fn navigating_the_active_camera_view_moves_a_custom_view_from_the_camera() {
    use effectcraft_geom::Vec3;
    let mut s = session();
    let cid = s.active_comp_id().unwrap();
    let cam = s.execute("layer.newCamera", json!({"position": [200, 100, -700], "poi": [400, 220, 0]})).unwrap()["layer"].as_u64().unwrap();
    let (pos, poi) = (prop(&s, cam, "transform/position").as_vec3(), prop(&s, cam, "transform/poi").as_vec3());
    let (undo, rev) = (s.history.undo.len(), s.revision);
    s.execute("camera.orbit", json!({"yaw": 0, "pitch": 0, "navigate": true})).unwrap();
    assert_eq!(s.state.views3d[&cid].current, View3D::Custom1);
    let v = view_cam(&s, View3D::Custom1);
    assert!((v.eye - Vec3::from(pos)).length() < 1e-6, "starts at the camera: {:?}", v.eye);
    assert!((v.forward() - (Vec3::from(poi) - Vec3::from(pos)).normalize()).length() < 1e-9, "looking where the camera looks");
    s.execute("camera.orbit", json!({"yaw": 20, "pitch": -10, "navigate": true})).unwrap();
    assert!((view_cam(&s, View3D::Custom1).eye - Vec3::from(pos)).length() > 1.0, "the view turned");
    assert_eq!((prop(&s, cam, "transform/position").as_vec3(), prop(&s, cam, "transform/poi").as_vec3()), (pos, poi), "the camera layer stayed put");
    assert_eq!((s.history.undo.len(), s.revision), (undo, rev), "nothing to undo");
    s.execute("view.3d.last", json!({})).unwrap();
    assert_eq!(s.state.views3d[&cid].current, View3D::ActiveCamera, "Switch to Last 3D View goes back to the camera");
    // No camera layer.
    let mut s = session();
    assert!(s.execute("camera.orbit", json!({"yaw": 20})).is_err(), "the toolbar tool needs a camera layer");
    s.execute("camera.orbit", json!({"yaw": 0, "navigate": true})).unwrap();
    let start = effectcraft_render::three_d::camera::default_camera(640.0, 360.0);
    let v = view_cam(&s, View3D::Custom1);
    assert!((v.eye - start.eye).length() < 1e-6 && (v.forward() - start.forward()).length() < 1e-9, "starts at the default camera");
}

/// With a camera picked by name in the Active Camera view (`view.set3DView` with `layer`),
/// navigation starts from that camera, the one the view looks through, not from the comp's active
/// camera. Breaks if `leave_camera_view` reads the comp's active camera.
#[test]
fn navigation_starts_from_the_camera_picked_for_the_view() {
    use effectcraft_geom::Vec3;
    let mut s = session();
    let cid = s.active_comp_id().unwrap();
    let camera = |s: &mut Session, name: &str, position: [i32; 3]| {
        s.execute("layer.newCamera", json!({"name": name, "position": position, "poi": [320, 180, 0]})).unwrap()["layer"].as_u64().unwrap()
    };
    let picked = camera(&mut s, "Picked", [-300, 100, -600]);
    camera(&mut s, "Above", [800, 300, -900]);
    s.execute("view.set3DView", json!({"view": "activeCamera", "layer": picked})).unwrap();
    s.execute("camera.orbit", json!({"yaw": 0, "pitch": 0, "navigate": true})).unwrap();
    assert_eq!(s.state.views3d[&cid].current, View3D::Custom1);
    let pos = Vec3::from(prop(&s, picked, "transform/position").as_vec3());
    let v = view_cam(&s, View3D::Custom1);
    assert!((v.eye - pos).length() < 1e-6, "starts at the picked camera: {:?}", v.eye);
}

/// The view navigation starts from the Active Camera view turns about what the camera looks at:
/// for a two-node camera its point of interest, however far that is from the Zoom distance, so an
/// orbit keeps the camera's distance to it. It still looks where the camera looks when Rotation
/// turns the camera away from its point of interest, and a one-node camera, whose point of
/// interest is not in use, gets the point one Zoom ahead, as its own orbit does. Breaks if
/// `leave_camera_view` places the view's point of interest one Zoom ahead for every camera, takes
/// one off the view axis as it is, or reads one the camera does not use.
#[test]
fn the_view_navigation_starts_from_a_camera_turns_about_its_point_of_interest() {
    use effectcraft_geom::Vec3;
    let two_node =
        |s: &mut Session| s.execute("layer.newCamera", json!({"position": [200, 100, -700], "poi": [400, 220, 0]})).unwrap()["layer"].as_u64().unwrap();
    let mut s = session();
    let cid = s.active_comp_id().unwrap();
    let cam = two_node(&mut s);
    let (pos, poi) = (Vec3::from(prop(&s, cam, "transform/position").as_vec3()), Vec3::from(prop(&s, cam, "transform/poi").as_vec3()));
    s.execute("camera.orbit", json!({"yaw": 25, "pitch": -10, "navigate": true})).unwrap();
    let eye = Vec3::from(s.state.views3d[&cid].cams[&View3D::Custom1].eye);
    assert!((eye - pos).length() > 1.0, "the view turned");
    let (was, now) = ((pos - poi).length(), (eye - poi).length());
    assert!((now - was).abs() < 1e-6 * was, "about the camera's point of interest: its distance to it stays ({was} -> {now})");
    // The point of interest off the view axis (two-node), and not in use (one-node).
    for one_node in [false, true] {
        let mut s = session();
        let cid = s.active_comp_id().unwrap();
        let cam = two_node(&mut s);
        if one_node {
            s.execute("layer.autoOrient", json!({"layer": cam, "mode": "off"})).unwrap();
        }
        s.execute("prop.set", json!({"layer": cam, "path": "transform/rotationY", "value": 25})).unwrap();
        let layer = active_cam(&s);
        s.execute("camera.orbit", json!({"yaw": 0, "pitch": 0, "navigate": true})).unwrap();
        let v = view_cam(&s, View3D::Custom1);
        assert!(
            (v.forward() - layer.forward()).length() < 1e-9,
            "one-node {one_node}: looking where the camera looks: {:?} / {:?}",
            v.forward(),
            layer.forward()
        );
        let ahead = (Vec3::from(s.state.views3d[&cid].cams[&View3D::Custom1].poi) - v.eye).length();
        assert_eq!(
            (ahead - layer.zoom).abs() < 1e-6 * layer.zoom,
            one_node,
            "one-node {one_node}: only a camera without a point of interest turns one Zoom ahead ({ahead} / {})",
            layer.zoom
        );
    }
}

/// Navigation never overwrites a custom view the user has changed: an orbit of the Active Camera
/// view takes the first one still at its default, and with all three changed it refuses and
/// moves nothing, neither a view nor the camera layer.
#[test]
fn navigating_the_active_camera_view_keeps_the_changed_custom_views() {
    use effectcraft_geom::Vec3;
    let mut s = session();
    let cid = s.active_comp_id().unwrap();
    let cam = s.execute("layer.newCamera", json!({"position": [200, 100, -700], "poi": [400, 220, 0]})).unwrap()["layer"].as_u64().unwrap();
    let pos = Vec3::from(prop(&s, cam, "transform/position").as_vec3());
    // The user turns Custom View 1, then looks through the camera again.
    s.execute("view.3d.custom1", json!({})).unwrap();
    s.execute("camera.orbit", json!({"yaw": 30, "pitch": -10})).unwrap();
    let saved = s.state.views3d[&cid].cams[&View3D::Custom1];
    s.execute("view.3d.activeCamera", json!({})).unwrap();
    s.execute("camera.orbit", json!({"yaw": 0, "pitch": 0, "navigate": true})).unwrap();
    assert_eq!(s.state.views3d[&cid].current, View3D::Custom2, "the next custom view still at its default");
    assert!((view_cam(&s, View3D::Custom2).eye - pos).length() < 1e-6, "it starts at the camera");
    assert_eq!(s.state.views3d[&cid].cams[&View3D::Custom1], saved, "Custom View 1 keeps its angle");
    // With all three changed, nothing moves.
    s.execute("view.set3DViewCamera", json!({"view": "custom3", "eye": [500, 0, -900]})).unwrap();
    s.execute("view.3d.activeCamera", json!({})).unwrap();
    let before = s.state.views3d[&cid].clone();
    let (layer, undo, rev) = (prop(&s, cam, "transform/position").as_vec3(), s.history.undo.len(), s.revision);
    assert!(s.execute("camera.orbit", json!({"yaw": 20, "pitch": -10, "navigate": true})).is_err(), "says it cannot");
    assert_eq!(s.state.views3d[&cid], before, "no view moved, still looking through the camera");
    assert_eq!(prop(&s, cam, "transform/position").as_vec3(), layer, "the camera layer stayed put");
    assert_eq!((s.history.undo.len(), s.revision), (undo, rev), "nothing to undo");
}

fn views_of(s: &Session) -> effectcraft_render::three_d::Views3D {
    s.state.views3d.get(&s.active_comp_id().unwrap()).cloned().unwrap_or_default()
}

/// #3845: a press in any pane of a 2- or 4-view layout makes it the active pane
/// (`view.activatePane`); the View menu's 3D views then act on that pane, and every pane keeps
/// its view. A pane the layout does not show cannot be activated; going to 2 views, where the
/// top-right and bottom-left panes are gone, makes the right pane active.
#[test]
fn activate_pane_moves_current_and_menus_follow() {
    let mut s = session();
    s.execute("view.layout", json!({"views": 4})).unwrap();
    let r = s.execute("view.activatePane", json!({"position": 0})).unwrap();
    assert_eq!(r, json!({"position": 0, "view": "top"}));
    assert_eq!(views_of(&s).current, View3D::Top);
    s.execute("view.3d.left", json!({})).unwrap();
    let vs = views_of(&s);
    assert_eq!((vs.view_at(0), vs.view_at(3)), (View3D::Left, View3D::ActiveCamera));
    let got = s.execute("view.get3D", json!({})).unwrap();
    assert_eq!((got["view"].clone(), got["activePosition"].clone()), (json!("left"), json!(0)));
    assert_eq!(got["positions"], json!(["left", "front", "right", "activeCamera"]));
    s.execute("view.layout", json!({"views": 2})).unwrap();
    assert_eq!(views_of(&s).active(), 0, "position 0 is shown in the 2-view layout");
    s.execute("view.layout", json!({"views": 4})).unwrap();
    s.execute("view.activatePane", json!({"position": 1})).unwrap();
    s.execute("view.layout", json!({"views": 2})).unwrap();
    assert_eq!(views_of(&s).active(), 3, "top-right is not shown in 2 views: the right pane takes over");
    assert!(s.execute("view.activatePane", json!({"position": 2})).is_err(), "bottom-left is not shown in 2 views");
    assert!(s.execute("view.activatePane", json!({"position": 4})).is_err());
    assert!(s.execute("view.activatePane", json!({})).is_err());
    s.execute("view.layout", json!({"views": 1})).unwrap();
    assert!(s.execute("view.activatePane", json!({"position": 0})).is_err(), "one view shows the active pane only");
    s.execute("view.layout", json!({"views": 4})).unwrap();
    let vs = views_of(&s);
    assert_eq!((vs.active(), vs.view_at(0), vs.view_at(1)), (3, View3D::Left, View3D::Front), "4 -> 2 -> 1 -> 4 keeps every position's view");
}

/// `view.setPaneView` names a pane by its layout `position` (0 to 3) or, numbered as before, by
/// `pane` (0 = the active pane, 1 to 3 = positions 0 to 2), and echoes a `pane` it was given.
/// Choosing the active position's view is a 3D view switch (`current`, with Switch to Last 3D
/// View); another position is just stored.
#[test]
fn set_pane_view_by_position_or_pane() {
    let mut s = session();
    s.execute("view.layout", json!({"views": 4})).unwrap();
    let r = s.execute("view.setPaneView", json!({"position": 2, "view": "bottom"})).unwrap();
    assert_eq!((r["position"].clone(), r["activePosition"].clone()), (json!(2), json!(3)));
    assert!(r.get("pane").is_none(), "no pane number when the pane was named by position: {r}");
    assert_eq!(r["positions"], json!(["top", "front", "bottom", "activeCamera"]));
    assert_eq!(r["views"], json!(["activeCamera", "top", "front", "bottom"]));
    s.execute("view.activatePane", json!({"position": 2})).unwrap();
    assert_eq!(views_of(&s).current, View3D::Bottom);
    // `pane` 0 is the active pane, wherever it is; the answer echoes the number.
    let r = s.execute("view.setPaneView", json!({"pane": 0, "view": "custom1"})).unwrap();
    assert_eq!((r["position"].clone(), r["pane"].clone()), (json!(2), json!(0)));
    let vs = views_of(&s);
    assert_eq!((vs.current, vs.last, vs.view_at(2)), (View3D::Custom1, View3D::Bottom, View3D::Custom1));
    // `pane` 1 to 3 are positions 0 to 2; the bottom-right position is reached by `position`.
    let r = s.execute("view.setPaneView", json!({"pane": 1, "view": "back"})).unwrap();
    assert_eq!((r["position"].clone(), r["pane"].clone()), (json!(0), json!(1)));
    s.execute("view.setPaneView", json!({"position": 3, "view": "custom3"})).unwrap();
    let vs = views_of(&s);
    assert_eq!([0, 1, 2, 3].map(|p| vs.view_at(p)), [View3D::Back, View3D::Front, View3D::Custom1, View3D::Custom3]);
    assert!(s.execute("view.setPaneView", json!({"position": 4, "view": "top"})).is_err());
    assert!(s.execute("view.setPaneView", json!({"view": "top"})).is_err(), "names no pane");
    assert!(s.execute("view.setPaneView", json!({"pane": 1, "position": 0, "view": "top"})).is_err(), "names it twice");
    // Editor states saved before positions existed load with the bottom-right pane active.
    let old: effectcraft_render::three_d::Views3D = serde_json::from_value(json!({"current": "Front", "panes": ["Left"]})).unwrap();
    assert_eq!((old.active(), old.current), (3, View3D::Front));
    assert_eq!([0, 1, 2, 3].map(|p| old.view_at(p)), [View3D::Left, View3D::Front, View3D::Right, View3D::Front]);
    let odd: effectcraft_render::three_d::Views3D = serde_json::from_value(json!({"current": "Top", "active": 200})).unwrap();
    assert_eq!(odd.active(), 3, "a position past the fourth is the bottom-right one");
    let back: crate::EditorState = serde_json::from_value(serde_json::to_value(&s.state).unwrap()).unwrap();
    assert_eq!(back.views3d, s.state.views3d);
}
