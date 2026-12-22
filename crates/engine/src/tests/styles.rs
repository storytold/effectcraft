//! Layer Styles commands: add/remove/show, eye switches, Global Light linkage, undo, serde.

use serde_json::json;

use crate::Session;

fn session() -> (Session, u64, u64) {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Styles", "width": 200, "height": 100, "frameRate": 30, "duration": 2})).unwrap();
    let a = s.execute("layer.newSolid", json!({"color": "#ffffff", "width": 40, "height": 40})).unwrap()["layer"].as_u64().unwrap();
    let b = s.execute("layer.newSolid", json!({"color": "#808080", "width": 40, "height": 40})).unwrap()["layer"].as_u64().unwrap();
    (s, a, b)
}

fn styles_of(s: &Session, layer: u64) -> Vec<(String, bool)> {
    let v = s.execute_query("layer.style.list", json!({"layer": layer}));
    v["styles"].as_array().unwrap().iter().map(|x| (x["style"].as_str().unwrap().to_string(), x["enabled"].as_bool().unwrap())).collect()
}

impl Session {
    fn execute_query(&self, id: &str, p: serde_json::Value) -> serde_json::Value {
        let mut c = Session { project: self.project.clone(), state: self.state.clone(), ..Default::default() };
        c.execute(id, p).unwrap()
    }
}

#[test]
fn add_remove_show_all_with_undo() {
    let (mut s, a, _) = session();
    s.execute("layer.select", json!({"layers": [a]})).unwrap();
    s.execute("layer.style.stroke", json!({})).unwrap();
    s.execute("layer.style.dropShadow", json!({})).unwrap();
    s.execute("layer.style.add", json!({"style": "Bevel and Emboss"})).unwrap();
    assert_eq!(styles_of(&s, a), vec![("dropShadow".into(), true), ("bevelEmboss".into(), true), ("stroke".into(), true)]);
    s.execute("prop.set", json!({"layer": a, "path": "layerStyles/dropShadow/distance", "value": 12})).unwrap();
    let v = s.execute("prop.get", json!({"layer": a, "path": "layerStyles/dropShadow/distance"})).unwrap();
    assert!(v.to_string().contains("12"));
    s.execute("layer.style.toggle", json!({"layer": a, "style": "stroke"})).unwrap();
    assert!(styles_of(&s, a).contains(&("stroke".into(), false)));
    s.execute("edit.undo", json!({})).unwrap();
    assert!(styles_of(&s, a).contains(&("stroke".into(), true)));
    s.execute("layer.style.remove", json!({"layer": a, "style": "bevelEmboss"})).unwrap();
    assert_eq!(styles_of(&s, a).len(), 2);
    s.execute("layer.style.removeAll", json!({})).unwrap();
    assert!(styles_of(&s, a).is_empty());
    let layer = s.active_comp().unwrap().layer(effectcraft_project::LayerId(a)).unwrap().clone();
    assert!(layer.layer_styles().is_none());
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(styles_of(&s, a).len(), 2);
    s.execute("edit.redo", json!({})).unwrap();
    assert!(styles_of(&s, a).is_empty());
    s.execute("layer.style.showAll", json!({})).unwrap();
    let all = styles_of(&s, a);
    assert!(all.iter().all(|(_, on)| !on));
    s.execute("layer.style.satin", json!({})).unwrap();
    assert!(styles_of(&s, a).contains(&("satin".into(), true)));
    s.execute("layer.style.removeAll", json!({})).unwrap();
    s.execute("layer.style.colorOverlay", json!({})).unwrap();
    s.execute("layer.style.remove", json!({"layer": a, "style": "Color Overlay"})).unwrap();
    assert!(s.active_comp().unwrap().layer(effectcraft_project::LayerId(a)).unwrap().layer_styles().is_none());
    assert!(!s.is_enabled("layer.style.convertToEditable"));
}

#[test]
fn global_light_is_shared_by_the_comp() {
    let (mut s, a, b) = session();
    s.execute("layer.style.dropShadow", json!({"layers": [a]})).unwrap();
    s.execute("layer.style.bevelEmboss", json!({"layers": [b]})).unwrap();
    // Editing one layer's Global Light Angle updates the other layer and the comp.
    s.execute("prop.set", json!({"layer": a, "path": "layerStyles/blendingOptions/globalLightAngle", "value": 45})).unwrap();
    let bv = s.execute("prop.get", json!({"layer": b, "path": "layerStyles/blendingOptions/globalLightAngle"})).unwrap();
    assert!(bv.to_string().contains("45"), "{bv}");
    let gl = s.execute("layer.style.globalLight", json!({})).unwrap();
    assert_eq!(gl["angle"].as_f64(), Some(45.0));
    // The command sets both and new style groups pick it up.
    s.execute("layer.style.globalLight", json!({"angle": 10, "altitude": 60})).unwrap();
    let c = s.execute("layer.newSolid", json!({"color": "#ff0000", "width": 10, "height": 10})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.style.innerShadow", json!({"layers": [c]})).unwrap();
    for l in [a, b, c] {
        let v = s.execute("prop.get", json!({"layer": l, "path": "layerStyles/blendingOptions/globalLightAltitude"})).unwrap();
        assert!(v.to_string().contains("60"), "{l}: {v}");
    }
    // Undo restores the previous shared value on every layer.
    s.execute("edit.undo", json!({})).unwrap();
    s.execute("edit.undo", json!({})).unwrap();
    s.execute("edit.undo", json!({})).unwrap();
    let v = s.execute("prop.get", json!({"layer": b, "path": "layerStyles/blendingOptions/globalLightAngle"})).unwrap();
    assert!(v.to_string().contains("45"), "{v}");
}

#[test]
fn styles_render_and_round_trip() {
    let (mut s, a, _) = session();
    s.execute("layer.style.stroke", json!({"layers": [a]})).unwrap();
    s.execute("prop.set", json!({"layer": a, "path": "layerStyles/stroke/size", "value": 6})).unwrap();
    let cid = s.active_comp_id().unwrap();
    // Cached session render == uncached render, and the stroke shows outside the 40×40 square.
    let img = s.render(cid, s.time(), Default::default());
    let r = effectcraft_render::render_frame(&s.project, cid, s.time(), 1.0);
    assert_eq!(img.data, r.data);
    assert!(img.get(123, 50)[0] > 0.98 && img.get(123, 50)[1] < 0.02, "{:?}", img.get(123, 50));
    // Change the colour through a command: the cache must not serve stale pixels.
    s.execute("prop.set", json!({"layer": a, "path": "layerStyles/stroke/color", "value": [0, 0, 1, 1]})).unwrap();
    let img2 = s.render(cid, s.time(), Default::default());
    assert!(img2.get(123, 50)[2] > 0.98 && img2.get(123, 50)[0] < 0.02);
    // Serde round trip keeps styles and the comp's Global Light.
    s.execute("layer.style.globalLight", json!({"angle": 33})).unwrap();
    let json = serde_json::to_string(&*s.project).unwrap();
    let back: effectcraft_project::Project = serde_json::from_str(&json).unwrap();
    assert_eq!(back, *s.project);
    assert_eq!(back.comp(cid).unwrap().global_light.angle.value.as_f64(), 33.0);
}

fn set_gradients(doc: &mut serde_json::Value, colors: &serde_json::Value) {
    match doc {
        serde_json::Value::Object(m) => {
            if m.get("match").and_then(|v| v.as_str()) == Some("colors") {
                m.insert("value".into(), colors.clone());
            }
            m.values_mut().for_each(|v| set_gradients(v, colors));
        }
        serde_json::Value::Array(a) => a.iter_mut().for_each(|v| set_gradients(v, colors)),
        _ => {}
    }
}

#[test]
fn saved_gradient_overlays_keep_their_gradient() {
    let black_to_white =
        json!({"t": "Gradient", "v": {"colors": [[0.0, [0.0, 0.0, 0.0, 1.0]], [1.0, [1.0, 1.0, 1.0, 1.0]]], "opacities": [[0.0, 1.0], [1.0, 1.0]]}});
    let saved: effectcraft_keyframe::Value = serde_json::from_value(black_to_white.clone()).unwrap();
    let colors = "layerStyles/gradientOverlay/colors";
    let gradient = |s: &Session, l: u64| s.active_comp().unwrap().layer(effectcraft_project::LayerId(l)).unwrap().props.prop(colors).unwrap().value.clone();
    let (mut s, below, top_layer) = session();
    s.execute("layer.style.gradientOverlay", json!({"layers": [top_layer]})).unwrap();
    let cid = s.active_comp_id().unwrap();
    let top_and_bottom = |s: &Session| {
        let img = s.render(cid, s.time(), Default::default());
        (img.get(100, 31)[0], img.get(100, 68)[0])
    };
    let (top, bottom) = top_and_bottom(&s);
    assert!(top < 0.1 && bottom > 0.9, "a new overlay is dark at the top: {top} {bottom}");

    let mut doc: serde_json::Value = serde_json::from_str(&s.project.to_file_json().unwrap()).unwrap();
    set_gradients(&mut doc, &black_to_white);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("overlay.ecproj");
    std::fs::write(&path, doc.to_string()).unwrap();
    let mut t = Session::default();
    t.execute("file.open", json!({"path": path})).unwrap();
    assert_eq!(gradient(&t, top_layer), saved);
    let (top, bottom) = top_and_bottom(&t);
    assert!(top > 0.9 && bottom < 0.1, "the saved overlay is light at the top: {top} {bottom}");

    s.execute("layer.style.gradientOverlay", json!({"layers": [below]})).unwrap();
    let preset = json!({
        "effectcraftAnimationPreset": 4,
        "name": "Saved overlay",
        "properties": [{"path": colors, "value": black_to_white, "keys": [], "expression": null}],
    });
    s.execute("anim.applyPreset", json!({"preset": preset, "layers": [below]})).unwrap();
    assert_eq!(gradient(&s, below), saved);
}

/// #1389: Blending Options on a layer with no styles. `layer.style.add` with `blendingOptions`
/// creates the Layer Styles group with Blending Options only; with the same merge key as the
/// value set right after it, both are one undo step, and undoing it leaves no group behind.
#[test]
fn blending_options_alone_create_the_group_in_one_undo_step() {
    let (mut s, a, b) = session();
    let undo = s.history.undo.len();
    let r = s.execute("layer.style.add", json!({"layers": [a], "style": "blendingOptions", "merge": "bo"})).unwrap();
    assert_eq!(r["styles"][0]["style"], "blendingOptions", "{r}");
    let layer = s.active_comp().unwrap().layer(effectcraft_project::LayerId(a)).unwrap().clone();
    let g = layer.layer_styles().expect("the group is created");
    assert!(g.sub("blendingOptions").is_some());
    assert!(styles_of(&s, a).is_empty(), "no style is added with it");
    s.execute("prop.set", json!({"layer": a, "path": "layerStyles/blendingOptions/advancedBlending/fillOpacity", "value": 40, "merge": "bo"})).unwrap();
    s.execute("prop.set", json!({"layer": a, "path": "layerStyles/blendingOptions/advancedBlending/fillOpacity", "value": 30, "merge": "bo"})).unwrap();
    assert_eq!(s.history.undo.len(), undo + 1, "creating the group and setting the value are one step");
    // The other layer is untouched, and Global Light is the comp's.
    assert!(s.active_comp().unwrap().layer(effectcraft_project::LayerId(b)).unwrap().layer_styles().is_none());
    let gl = s.execute("prop.get", json!({"layer": a, "path": "layerStyles/blendingOptions/globalLightAngle"})).unwrap();
    assert!(gl.to_string().contains("120"), "{gl}");
    s.execute("edit.undo", json!({})).unwrap();
    assert!(s.active_comp().unwrap().layer(effectcraft_project::LayerId(a)).unwrap().layer_styles().is_none(), "one undo removes the group");
    // By display name too.
    s.execute("layer.style.add", json!({"layers": [a], "style": "Blending Options"})).unwrap();
    assert!(s.active_comp().unwrap().layer(effectcraft_project::LayerId(a)).unwrap().layer_styles().is_some());
}

/// Removing the last style keeps a Layer Styles group whose Blending Options were changed (a
/// group with Blending Options only is a state of its own since #1389); at their defaults the
/// group goes, as before.
#[test]
fn removing_the_last_style_keeps_changed_blending_options() {
    let (mut s, a, b) = session();
    let fill = "layerStyles/blendingOptions/advancedBlending/fillOpacity";
    s.execute("layer.style.add", json!({"layers": [a], "style": "blendingOptions"})).unwrap();
    s.execute("prop.set", json!({"layer": a, "path": fill, "value": 40})).unwrap();
    s.execute("layer.style.dropShadow", json!({"layers": [a]})).unwrap();
    s.execute("layer.style.remove", json!({"layer": a, "style": "dropShadow"})).unwrap();
    let v = s.execute("prop.get", json!({"layer": a, "path": fill})).unwrap();
    assert_eq!(v["value"].as_f64(), Some(40.0), "{v}");
    assert!(styles_of(&s, a).is_empty());
    // At the defaults (here on the other layer, through the same command) the group goes.
    s.execute("layer.style.add", json!({"layers": [b], "style": "blendingOptions"})).unwrap();
    s.execute("layer.style.dropShadow", json!({"layers": [b]})).unwrap();
    s.execute("layer.style.remove", json!({"layer": b, "style": "dropShadow"})).unwrap();
    assert!(s.active_comp().unwrap().layer(effectcraft_project::LayerId(b)).unwrap().layer_styles().is_none());
}

fn link_every_style(doc: &mut serde_json::Value) {
    match doc {
        serde_json::Value::Object(m) => {
            if m.get("match").and_then(|v| v.as_str()) == Some("useGlobalLight") {
                m.insert("value".into(), json!({"t": "Bool", "v": true}));
            }
            m.values_mut().for_each(link_every_style);
        }
        serde_json::Value::Array(a) => a.iter_mut().for_each(link_every_style),
        _ => {}
    }
}

#[test]
fn saved_projects_and_presets_keep_use_global_light() {
    let (mut s, a, b) = session();
    s.execute("layer.style.dropShadow", json!({"layers": [a]})).unwrap();
    for (k, v) in [("size", 0), ("distance", 10), ("opacity", 100)] {
        s.execute("prop.set", json!({"layer": a, "path": format!("layerStyles/dropShadow/{k}"), "value": v})).unwrap();
    }
    let mut doc: serde_json::Value = serde_json::from_str(&s.project.to_file_json().unwrap()).unwrap();
    link_every_style(&mut doc);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("linked.ecproj");
    std::fs::write(&path, doc.to_string()).unwrap();
    let mut t = Session::default();
    t.execute("file.open", json!({"path": path})).unwrap();
    let linked = |t: &mut Session| t.execute("prop.get", json!({"layer": a, "path": "layerStyles/dropShadow/useGlobalLight"})).unwrap()["value"].clone();
    assert_eq!(linked(&mut t), json!(true));
    t.execute("layer.style.globalLight", json!({"angle": 0})).unwrap();
    let cid = t.active_comp_id().unwrap();
    let left_of_layer = |t: &Session| t.render(cid, t.time(), Default::default()).get(75, 50)[3];
    assert!(left_of_layer(&t) > 0.9, "the saved shadow falls away from Global Light at 0°");
    t.execute("prop.set", json!({"layer": a, "path": "layerStyles/dropShadow/useGlobalLight", "value": false})).unwrap();
    assert!(left_of_layer(&t) < 0.1, "unlinked, it follows its own Angle");

    s.execute("layer.style.dropShadow", json!({"layers": [b]})).unwrap();
    let preset = json!({
        "effectcraftAnimationPreset": 4,
        "name": "Linked shadow",
        "properties": [{"path": "layerStyles/dropShadow/useGlobalLight", "value": {"t": "Bool", "v": true}, "keys": [], "expression": null}],
    });
    s.execute("anim.applyPreset", json!({"preset": preset, "layers": [b]})).unwrap();
    let v = s.execute("prop.get", json!({"layer": b, "path": "layerStyles/dropShadow/useGlobalLight"})).unwrap();
    assert_eq!(v["value"], json!(true), "{v}");
}
