//! Layer attributes and methods written without `thisLayer.` that the prelude's list of
//! unqualified names left out (#5295): `cameraOption`, `lightOption` and `sampleImage`.

use super::*;
use effectcraft_project::LightKind;

/// The Expression Language menu inserts `sampleImage(…)` as it is written here. Every argument
/// reaches the layer's own method: the mask on A cuts [2, 2] unless `postEffect` is false, and the
/// time is not the expression's.
#[test]
fn sample_image_works_without_this_layer() {
    let mut f = fx();
    let alpha = |f: &Fx, args: &str| f.num(&format!("sampleImage({args})[3]"), 0.0);
    assert_close!(alpha(&f, "[10, 10]"), 1.0);
    assert_close!(alpha(&f, "[2, 2]"), 0.0);
    assert_close!(alpha(&f, "[2, 2], [0.5, 0.5], false"), 1.0);
    // Half of this box is outside the layer.
    assert_close!(alpha(&f, "[0, 10], [1, 1], false"), 0.5);
    f.layer_mut(f.a).props.prop_mut("masks/Mask 1/opacity").unwrap().keys =
        vec![Keyframe::new(secs(0.0), Value::Scalar(100.0)), Keyframe::new(secs(1.0), Value::Scalar(0.0))];
    assert_close!(alpha(&f, "[10, 10], [0.5, 0.5], true, 1"), 0.0);
}

#[test]
fn camera_and_light_options_work_without_this_layer() {
    let mut f = fx();
    let comp = f.p.comp(f.cid).unwrap().clone();
    let camera = build::layer(&mut f.p, &comp, "Camera", LayerSource::Camera, (200, 100), None);
    let light = build::layer(&mut f.p, &comp, "Light", LayerSource::Light { kind: LightKind::Point }, (200, 100), None);
    let (cam, lamp) = (camera.id, light.id);
    let layers = &mut f.p.comp_mut(f.cid).unwrap().layers;
    layers.push(camera);
    layers.push(light);
    f.layer_mut(cam).props.prop_mut("cameraOptions/zoom").unwrap().value = Value::Scalar(640.0);
    f.layer_mut(lamp).props.prop_mut("lightOptions/intensity").unwrap().value = Value::Scalar(75.0);
    let on = |layer: LayerId, code: &str| f.ev(layer, POS, &format!("[{code}, 0, 0]"), 0.0).map(|v| v.as_vec3()[0]);
    assert_eq!(on(cam, "cameraOption.zoom"), Ok(640.0));
    assert_eq!(on(lamp, "lightOption.intensity"), Ok(75.0));
    // A layer without the group says so, as `thisLayer.cameraOption` does.
    let missing = on(f.a, "cameraOption.zoom");
    assert!(missing.as_ref().is_err_and(|e| e.contains("cameraOptions")), "{missing:?}");
    assert_eq!(missing, on(f.a, "thisLayer.cameraOption.zoom"));
}

/// Before they were names of their own, these could only be an expression's variables; they still
/// can, for that expression alone.
#[test]
fn an_expression_can_still_use_these_names_for_its_variables() {
    let f = fx();
    for name in ["cameraOption", "lightOption", "sampleImage"] {
        assert_close!(f.num(&format!("var {name} = 7; {name}"), 0.0), 7.0);
    }
    assert_close!(f.num("sampleImage([10, 10])[3]", 0.0), 1.0);
}
