//! Layer and Composition menu commands whose effect no other test checks: Pre-compose copies the
//! composition's settings, and the Layer ▸ Switches rows unlock every layer and turn expressions
//! off and on, each as one undo step.
use effectcraft_engine::Session;
use effectcraft_project::{ItemId, Layer, LayerId, Renderer};
use serde_json::json;

fn solid(s: &mut Session) -> u64 {
    s.execute("layer.newSolid", json!({"color": "#ff0000", "width": 20, "height": 10})).unwrap()["layer"].as_u64().unwrap()
}

fn layer(s: &Session, id: u64) -> Layer {
    s.active_comp().unwrap().layer(LayerId(id)).unwrap().clone()
}

/// The new composition takes the pixel aspect, motion blur, renderer, background, frame rate and
/// the Preserve flags of the one it was made in (After Effects' Pre-compose).
#[test]
fn precompose_keeps_the_composition_settings() {
    let mut s = Session::default();
    let settings = json!({"name": "Main", "width": 64, "height": 36, "frameRate": 25, "pixelAspect": 2.0, "shutterAngle": 90,
        "motionBlurSamples": 8, "renderer": "advanced3D", "background": [0.2, 0.3, 0.4]});
    s.execute("comp.new", settings).unwrap();
    s.execute_checked("comp.settings", json!({"preserveFrameRate": true, "preserveResolution": true})).unwrap();
    let a = solid(&mut s);
    let r = s.execute("layer.precompose", json!({"layers": [a], "name": "Inner"})).unwrap();
    let inner = s.project.comp(ItemId(r["comp"].as_u64().unwrap())).unwrap();
    assert_eq!((inner.pixel_aspect, inner.shutter_angle, inner.motion_blur_samples), (2.0, 90.0, 8));
    assert_eq!((inner.renderer, inner.background), (Renderer::Advanced3D, [0.2, 0.3, 0.4]));
    assert_eq!(inner.frame_rate.as_f64(), 25.0);
    assert!(inner.preserve_frame_rate && inner.preserve_resolution);
}

#[test]
fn unlock_all_and_the_expressions_switch_apply_and_undo() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Switches", "width": 64, "height": 36})).unwrap();
    let (a, b) = (solid(&mut s), solid(&mut s));
    s.execute("layer.setSwitch", json!({"layers": [a, b], "switch": "lock"})).unwrap();
    assert!(layer(&s, a).switches.locked && layer(&s, b).switches.locked);
    s.execute("layer.unlockAll", json!({})).unwrap();
    assert!(!layer(&s, a).switches.locked && !layer(&s, b).switches.locked);
    s.execute("edit.undo", json!({})).unwrap();
    assert!(layer(&s, a).switches.locked && layer(&s, b).switches.locked, "Unlock All is one undo step");
    s.execute("layer.unlockAll", json!({})).unwrap();

    let enabled = |s: &Session| layer(s, a).props.prop("transform/opacity").unwrap().expr.as_ref().unwrap().enabled;
    s.execute("prop.setExpression", json!({"layer": a, "path": "transform/opacity", "expression": "50"})).unwrap();
    s.execute("layer.expressions", json!({"layers": [a], "enabled": false})).unwrap();
    assert!(!enabled(&s));
    s.execute("layer.expressions", json!({"layers": [a], "enabled": true})).unwrap();
    assert!(enabled(&s));
    s.execute("edit.undo", json!({})).unwrap();
    assert!(!enabled(&s), "turning expressions back on is one undo step");
}
