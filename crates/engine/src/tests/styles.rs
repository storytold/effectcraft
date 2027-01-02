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

fn layer_of(s: &Session, id: u64) -> effectcraft_project::Layer {
    s.active_comp().unwrap().layer(effectcraft_project::LayerId(id)).unwrap().clone()
}

fn group_uid(s: &Session, layer: u64, path: &str) -> u64 {
    layer_of(s, layer).props.group(path).unwrap().uid
}

fn select_row(s: &mut Session, layer: u64, uid: u64) {
    s.execute("prop.select", json!({"layer": layer, "prop": uid, "selectKeys": false})).unwrap();
}

fn distance(s: &Session, layer: u64) -> f64 {
    s.execute_query("prop.get", json!({"layer": layer, "path": "layerStyles/dropShadow/distance"}))["value"].as_f64().unwrap()
}

fn fill_opacity(s: &Session, layer: u64) -> f64 {
    s.execute_query("prop.get", json!({"layer": layer, "path": "layerStyles/blendingOptions/advancedBlending/fillOpacity"}))["value"].as_f64().unwrap()
}

fn global_angle(s: &Session, layer: u64) -> f64 {
    s.execute_query("prop.get", json!({"layer": layer, "path": "layerStyles/blendingOptions/globalLightAngle"}))["value"].as_f64().unwrap()
}

fn collect_uids(g: &effectcraft_project::PropGroup, out: &mut Vec<u64>) {
    out.push(g.uid);
    for c in &g.children {
        out.push(c.uid());
        if let effectcraft_project::Node::Group(child) = c {
            collect_uids(child, out);
        }
    }
}

#[test]
fn copy_paste_layer_styles_between_layers_with_undo() {
    let (mut s, a, b) = session();
    s.execute("layer.style.dropShadow", json!({"layers": [a]})).unwrap();
    s.execute("layer.style.stroke", json!({"layers": [a]})).unwrap();
    s.execute("prop.set", json!({"layer": a, "path": "layerStyles/dropShadow/distance", "value": 18})).unwrap();
    s.execute("prop.set", json!({"layer": a, "path": "layerStyles/blendingOptions/advancedBlending/fillOpacity", "value": 40})).unwrap();
    let src = group_uid(&s, a, "layerStyles");
    select_row(&mut s, a, src);
    s.execute("edit.copy", json!({})).unwrap();
    assert_eq!(s.state.style_clipboard.len(), 1);
    assert!(s.state.clipboard.is_empty(), "Copy of Layer Styles copies the styles, not the layer");
    s.execute("layer.select", json!({"layers": [b]})).unwrap();
    let n_layers = s.active_comp().unwrap().layers.len();
    let undo = s.history.undo.len();
    s.execute("edit.paste", json!({})).unwrap();
    assert_eq!(s.active_comp().unwrap().layers.len(), n_layers, "no layer pasted");
    assert_eq!(s.history.undo.len(), undo + 1, "one undo step");
    assert_eq!(styles_of(&s, b), vec![("dropShadow".into(), true), ("stroke".into(), true)]);
    assert_eq!(distance(&s, b), 18.0);
    assert_eq!(fill_opacity(&s, b), 40.0);
    let mut src_uids = vec![];
    collect_uids(layer_of(&s, a).layer_styles().unwrap(), &mut src_uids);
    let mut dst_uids = vec![];
    collect_uids(layer_of(&s, b).layer_styles().unwrap(), &mut dst_uids);
    assert!(dst_uids.iter().all(|u| !src_uids.contains(u)), "fresh uids");
    s.execute("edit.undo", json!({})).unwrap();
    assert!(layer_of(&s, b).layer_styles().is_none());
    assert_eq!(styles_of(&s, a).len(), 2);
}

#[test]
fn copy_one_style_leaves_the_targets_other_styles() {
    let (mut s, a, b) = session();
    s.execute("layer.style.dropShadow", json!({"layers": [a]})).unwrap();
    s.execute("prop.set", json!({"layer": a, "path": "layerStyles/dropShadow/distance", "value": 22})).unwrap();
    s.execute("layer.style.stroke", json!({"layers": [b]})).unwrap();
    s.execute("prop.set", json!({"layer": b, "path": "layerStyles/stroke/size", "value": 9})).unwrap();
    let shadow = group_uid(&s, a, "layerStyles/dropShadow");
    select_row(&mut s, a, shadow);
    s.execute("edit.copy", json!({})).unwrap();
    assert_eq!(s.state.style_clipboard.len(), 1);
    assert_eq!(s.state.style_clipboard[0].match_id, "dropShadow");
    s.execute("layer.select", json!({"layers": [b]})).unwrap();
    s.execute("edit.paste", json!({})).unwrap();
    assert_eq!(styles_of(&s, b), vec![("dropShadow".into(), true), ("stroke".into(), true)]);
    assert_eq!(distance(&s, b), 22.0);
    let size = s.execute("prop.get", json!({"layer": b, "path": "layerStyles/stroke/size"})).unwrap();
    assert_eq!(size["value"].as_f64(), Some(9.0), "{size}");
}

#[test]
fn paste_replaces_an_existing_drop_shadow() {
    let (mut s, a, b) = session();
    s.execute("layer.style.dropShadow", json!({"layers": [a]})).unwrap();
    s.execute("prop.set", json!({"layer": a, "path": "layerStyles/dropShadow/distance", "value": 30})).unwrap();
    s.execute("layer.style.dropShadow", json!({"layers": [b]})).unwrap();
    s.execute("prop.set", json!({"layer": b, "path": "layerStyles/dropShadow/distance", "value": 4})).unwrap();
    let shadow = group_uid(&s, a, "layerStyles/dropShadow");
    select_row(&mut s, a, shadow);
    s.execute("edit.copy", json!({})).unwrap();
    s.execute("layer.select", json!({"layers": [b]})).unwrap();
    s.execute("edit.paste", json!({})).unwrap();
    assert_eq!(styles_of(&s, b), vec![("dropShadow".into(), true)]);
    assert_eq!(distance(&s, b), 30.0);
}

#[test]
fn pasted_style_keeps_keys_and_expressions() {
    let (mut s, a, b) = session();
    s.execute("layer.style.dropShadow", json!({"layers": [a]})).unwrap();
    let uid = layer_of(&s, a).props.prop("layerStyles/dropShadow/distance").unwrap().uid;
    s.execute("prop.addKey", json!({"layer": a, "prop": uid, "time": 0.0, "value": 8})).unwrap();
    s.execute("prop.addKey", json!({"layer": a, "prop": uid, "time": 1.0, "value": 24})).unwrap();
    s.execute("prop.setExpression", json!({"layer": a, "prop": uid, "expression": "time * 10"})).unwrap();
    let shadow = group_uid(&s, a, "layerStyles/dropShadow");
    select_row(&mut s, a, shadow);
    s.execute("edit.copy", json!({})).unwrap();
    s.execute("layer.select", json!({"layers": [b]})).unwrap();
    s.execute("edit.paste", json!({})).unwrap();
    let pr = layer_of(&s, b).props.prop("layerStyles/dropShadow/distance").unwrap().clone();
    assert_eq!(pr.keys.len(), 2);
    assert_eq!(pr.keys[0].time, effectcraft_time::Tick::ZERO);
    assert_eq!(pr.keys[1].time, effectcraft_time::Tick::from_seconds_f64(1.0));
    assert_eq!(pr.expr.as_ref().map(|e| e.text.as_str()), Some("time * 10"));
}

#[test]
fn paste_styles_onto_two_layers_is_one_undo_step() {
    let (mut s, a, b) = session();
    let c = s.execute("layer.newSolid", json!({"color": "#000000", "width": 20, "height": 20})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.style.dropShadow", json!({"layers": [a]})).unwrap();
    s.execute("prop.set", json!({"layer": a, "path": "layerStyles/dropShadow/distance", "value": 14})).unwrap();
    let styles = group_uid(&s, a, "layerStyles");
    select_row(&mut s, a, styles);
    s.execute("edit.copy", json!({})).unwrap();
    s.execute("layer.select", json!({"layers": [b, c]})).unwrap();
    let undo = s.history.undo.len();
    s.execute("edit.paste", json!({})).unwrap();
    assert_eq!(s.history.undo.len(), undo + 1);
    assert_eq!(distance(&s, b), 14.0);
    assert_eq!(distance(&s, c), 14.0);
    s.execute("edit.undo", json!({})).unwrap();
    assert!(layer_of(&s, b).layer_styles().is_none());
    assert!(layer_of(&s, c).layer_styles().is_none());
}

#[test]
fn paste_styles_across_comps_keeps_the_destination_global_light() {
    let (mut s, a, _) = session();
    s.execute("layer.style.dropShadow", json!({"layers": [a]})).unwrap();
    s.execute("layer.style.globalLight", json!({"angle": 10})).unwrap();
    s.execute("prop.set", json!({"layer": a, "path": "layerStyles/dropShadow/distance", "value": 16})).unwrap();
    let styles = group_uid(&s, a, "layerStyles");
    select_row(&mut s, a, styles);
    s.execute("edit.copy", json!({})).unwrap();
    let dest_id =
        s.execute("comp.new", json!({"name": "Dest", "width": 200, "height": 100, "frameRate": 30, "duration": 2})).unwrap()["comp"].as_u64().unwrap();
    s.execute("comp.open", json!({"comp": dest_id})).unwrap();
    let b = s.execute("layer.newSolid", json!({"color": "#ffffff", "width": 40, "height": 40})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.style.globalLight", json!({"angle": 45})).unwrap();
    s.execute("layer.select", json!({"layers": [b]})).unwrap();
    s.execute("edit.paste", json!({})).unwrap();
    assert_eq!(distance(&s, b), 16.0);
    assert_eq!(global_angle(&s, b), 45.0, "destination Global Light stays");
    let gl = s.execute("layer.style.globalLight", json!({})).unwrap();
    assert_eq!(gl["angle"].as_f64(), Some(45.0), "{gl}");
}

#[test]
fn paste_styles_skips_locked_camera_and_adjustment_targets() {
    let (mut s, a, b) = session();
    s.execute("layer.style.dropShadow", json!({"layers": [a]})).unwrap();
    let shadow = group_uid(&s, a, "layerStyles/dropShadow");
    select_row(&mut s, a, shadow);
    s.execute("edit.copy", json!({})).unwrap();
    s.execute("layer.setSwitch", json!({"layers": [b], "switch": "lock", "value": true})).unwrap();
    s.execute("layer.select", json!({"layers": [b]})).unwrap();
    let before = serde_json::to_string(&*s.project).unwrap();
    assert!(s.execute("edit.paste", json!({})).is_err());
    assert_eq!(serde_json::to_string(&*s.project).unwrap(), before);
    s.execute("layer.setSwitch", json!({"layers": [b], "switch": "lock", "value": false})).unwrap();
    let cam = s.execute("layer.newCamera", json!({})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.select", json!({"layers": [cam]})).unwrap();
    let before = serde_json::to_string(&*s.project).unwrap();
    assert!(s.execute("edit.paste", json!({})).is_err());
    assert_eq!(serde_json::to_string(&*s.project).unwrap(), before);
    s.execute("layer.setSwitch", json!({"layers": [b], "switch": "adjustment", "value": true})).unwrap();
    s.execute("layer.select", json!({"layers": [b]})).unwrap();
    let before = serde_json::to_string(&*s.project).unwrap();
    assert!(s.execute("edit.paste", json!({})).is_err());
    assert_eq!(serde_json::to_string(&*s.project).unwrap(), before);
    s.execute("layer.setSwitch", json!({"layers": [b], "switch": "adjustment", "value": false})).unwrap();
    s.execute("layer.select", json!({"layers": [b, cam]})).unwrap();
    s.execute("edit.paste", json!({})).unwrap();
    assert_eq!(styles_of(&s, b), vec![("dropShadow".into(), true)]);
}

#[test]
fn copying_styles_and_layers_clear_each_others_clipboard() {
    let (mut s, a, b) = session();
    s.execute("layer.style.dropShadow", json!({"layers": [a]})).unwrap();
    let shadow = group_uid(&s, a, "layerStyles/dropShadow");
    select_row(&mut s, a, shadow);
    s.execute("edit.copy", json!({})).unwrap();
    assert!(!s.state.style_clipboard.is_empty());
    s.execute("layer.select", json!({"layers": [a]})).unwrap();
    s.state.selected_props.clear();
    s.execute("edit.copy", json!({})).unwrap();
    assert!(s.state.style_clipboard.is_empty());
    assert!(!s.state.clipboard.is_empty());
    let shadow = group_uid(&s, a, "layerStyles/dropShadow");
    select_row(&mut s, a, shadow);
    s.execute("edit.copy", json!({})).unwrap();
    assert!(s.state.clipboard.is_empty());
    assert!(!s.state.style_clipboard.is_empty());
    s.execute("layer.select", json!({"layers": [b]})).unwrap();
    let n = s.active_comp().unwrap().layers.len();
    s.execute("edit.paste", json!({})).unwrap();
    assert_eq!(s.active_comp().unwrap().layers.len(), n, "styles paste, not a layer");
}

#[test]
fn leaf_distance_copy_still_pastes_as_a_property_value() {
    let (mut s, a, b) = session();
    s.execute("layer.style.dropShadow", json!({"layers": [a]})).unwrap();
    s.execute("layer.style.dropShadow", json!({"layers": [b]})).unwrap();
    s.execute("prop.set", json!({"layer": a, "path": "layerStyles/dropShadow/distance", "value": 27})).unwrap();
    let uid = layer_of(&s, a).props.prop("layerStyles/dropShadow/distance").unwrap().uid;
    select_row(&mut s, a, uid);
    s.execute("edit.copy", json!({})).unwrap();
    assert!(s.state.style_clipboard.is_empty());
    assert!(!s.state.value_clipboard.is_empty());
    s.execute("layer.select", json!({"layers": [b]})).unwrap();
    s.execute("edit.paste", json!({})).unwrap();
    assert_eq!(distance(&s, b), 27.0);
    assert_eq!(s.active_comp().unwrap().layers.len(), 2);
}

#[test]
fn cut_of_drop_shadow_removes_it_and_paste_restores_it() {
    let (mut s, a, _) = session();
    s.execute("layer.style.dropShadow", json!({"layers": [a]})).unwrap();
    s.execute("layer.style.stroke", json!({"layers": [a]})).unwrap();
    s.execute("prop.set", json!({"layer": a, "path": "layerStyles/dropShadow/distance", "value": 19})).unwrap();
    let shadow = group_uid(&s, a, "layerStyles/dropShadow");
    select_row(&mut s, a, shadow);
    s.execute("edit.cut", json!({})).unwrap();
    assert_eq!(styles_of(&s, a), vec![("stroke".into(), true)]);
    assert_eq!(s.active_comp().unwrap().layers.len(), 2, "the layer stays");
    s.execute("layer.select", json!({"layers": [a]})).unwrap();
    s.execute("edit.paste", json!({})).unwrap();
    assert_eq!(styles_of(&s, a), vec![("dropShadow".into(), true), ("stroke".into(), true)]);
    assert_eq!(distance(&s, a), 19.0);
}

#[test]
fn copy_paste_styles_between_footage_layers() {
    use effectcraft_project::{Footage, FootageKind};
    struct Probe;
    impl crate::Importer for Probe {
        fn probe(&self, path: &str) -> Result<Footage, String> {
            Ok(Footage { path: path.into(), kind: FootageKind::Still, width: 40, height: 40, has_video: true, ..Default::default() })
        }
    }
    let mut s = Session { importer: Some(std::sync::Arc::new(Probe)), ..Default::default() };
    s.execute("comp.new", json!({"name": "Footage", "width": 200, "height": 100, "frameRate": 30, "duration": 2})).unwrap();
    s.execute("file.import", json!({"paths": ["/drop/a.png", "/drop/b.png"], "addToComp": true})).unwrap();
    let named = |s: &Session, name: &str| s.active_comp().unwrap().layers.iter().find(|l| l.name == name).unwrap().id.0;
    let (a, b) = (named(&s, "a.png"), named(&s, "b.png"));
    assert!(layer_of(&s, a).can_have_styles() && layer_of(&s, b).can_have_styles());
    s.execute("layer.style.dropShadow", json!({"layers": [a]})).unwrap();
    s.execute("prop.set", json!({"layer": a, "path": "layerStyles/dropShadow/distance", "value": 21})).unwrap();
    let styles = group_uid(&s, a, "layerStyles");
    select_row(&mut s, a, styles);
    s.execute("edit.copy", json!({})).unwrap();
    s.execute("layer.select", json!({"layers": [b]})).unwrap();
    let n = s.active_comp().unwrap().layers.len();
    s.execute("edit.paste", json!({})).unwrap();
    assert_eq!(s.active_comp().unwrap().layers.len(), n);
    assert_eq!(distance(&s, b), 21.0);
}

#[test]
fn paste_whole_group_replaces_the_targets_styles() {
    let (mut s, a, b) = session();
    s.execute("layer.style.dropShadow", json!({"layers": [a]})).unwrap();
    s.execute("prop.set", json!({"layer": a, "path": "layerStyles/dropShadow/distance", "value": 11})).unwrap();
    s.execute("layer.style.stroke", json!({"layers": [b]})).unwrap();
    let styles = group_uid(&s, a, "layerStyles");
    select_row(&mut s, a, styles);
    s.execute("edit.copy", json!({})).unwrap();
    s.execute("layer.select", json!({"layers": [b]})).unwrap();
    s.execute("edit.paste", json!({})).unwrap();
    assert_eq!(styles_of(&s, b), vec![("dropShadow".into(), true)]);
    assert_eq!(distance(&s, b), 11.0);
}

#[test]
fn copy_named_style_from_another_comp() {
    let (mut s, a, b) = session();
    let home = s.active_comp_id().unwrap().0;
    s.execute("layer.style.dropShadow", json!({"layers": [a]})).unwrap();
    s.execute("prop.set", json!({"layer": a, "path": "layerStyles/dropShadow/distance", "value": 13})).unwrap();
    let src = s.execute("comp.new", json!({"name": "Src", "width": 200, "height": 100, "frameRate": 30, "duration": 2})).unwrap()["comp"].as_u64().unwrap();
    s.execute("comp.open", json!({"comp": src})).unwrap();
    let c = s.execute("layer.newSolid", json!({"color": "#ffffff", "width": 40, "height": 40})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.style.dropShadow", json!({"layers": [c]})).unwrap();
    s.execute("prop.set", json!({"layer": c, "path": "layerStyles/dropShadow/distance", "value": 28})).unwrap();
    s.execute("comp.open", json!({"comp": home})).unwrap();
    s.execute("layer.style.copy", json!({"comp": src, "layer": c, "style": "dropShadow"})).unwrap();
    assert_eq!(s.state.style_clipboard.len(), 1);
    assert_eq!(s.state.style_clipboard[0].match_id, "dropShadow");
    s.execute("layer.select", json!({"layers": [b]})).unwrap();
    s.execute("edit.paste", json!({})).unwrap();
    assert_eq!(distance(&s, b), 28.0);
}

#[test]
fn paste_clears_stale_keys_so_clear_removes_the_pasted_style() {
    let (mut s, a, b) = session();
    s.execute("layer.style.dropShadow", json!({"layers": [a]})).unwrap();
    s.execute("layer.style.dropShadow", json!({"layers": [b]})).unwrap();
    let uid = layer_of(&s, b).props.prop("layerStyles/dropShadow/distance").unwrap().uid;
    s.execute("prop.addKey", json!({"layer": b, "prop": uid, "time": 0.0, "value": 8})).unwrap();
    s.execute("prop.select", json!({"layer": b, "prop": uid, "selectKeys": true})).unwrap();
    assert!(!s.state.selected_keys.is_empty());
    let shadow = group_uid(&s, a, "layerStyles/dropShadow");
    select_row(&mut s, a, shadow);
    s.execute("edit.copy", json!({})).unwrap();
    s.execute("layer.select", json!({"layers": [b]})).unwrap();
    s.execute("prop.select", json!({"layer": b, "prop": uid, "selectKeys": true})).unwrap();
    assert!(!s.state.selected_keys.is_empty());
    s.execute("edit.paste", json!({})).unwrap();
    assert!(s.state.selected_keys.is_empty(), "paste replaces the style, so old keys must not stay selected");
    s.execute("edit.clear", json!({})).unwrap();
    assert!(layer_of(&s, b).props.group("layerStyles/dropShadow").is_none(), "the first Clear removes the pasted style");
}

#[test]
fn paste_into_another_comp_leaves_the_active_selection() {
    let (mut s, a, b) = session();
    let home = s.active_comp_id().unwrap().0;
    s.execute("layer.style.dropShadow", json!({"layers": [a]})).unwrap();
    s.execute("prop.set", json!({"layer": a, "path": "layerStyles/dropShadow/distance", "value": 17})).unwrap();
    let shadow = group_uid(&s, a, "layerStyles/dropShadow");
    select_row(&mut s, a, shadow);
    s.execute("edit.copy", json!({})).unwrap();
    let dest = s.execute("comp.new", json!({"name": "Dest", "width": 200, "height": 100, "frameRate": 30, "duration": 2})).unwrap()["comp"].as_u64().unwrap();
    s.execute("comp.open", json!({"comp": dest})).unwrap();
    let c = s.execute("layer.newSolid", json!({"color": "#000000", "width": 40, "height": 40})).unwrap()["layer"].as_u64().unwrap();
    s.execute("comp.open", json!({"comp": home})).unwrap();
    s.execute("layer.select", json!({"layers": [b]})).unwrap();
    let before_layers = s.state.selected_layers.clone();
    let before_props = s.state.selected_props.clone();
    s.execute("layer.style.paste", json!({"comp": dest, "layers": [c]})).unwrap();
    assert_eq!(s.state.selected_layers, before_layers);
    assert_eq!(s.state.selected_props, before_props);
    s.execute("comp.open", json!({"comp": dest})).unwrap();
    assert_eq!(distance(&s, c), 17.0);
}

#[test]
fn style_copy_advances_the_copies_counter() {
    let (mut s, a, _) = session();
    s.execute("layer.style.dropShadow", json!({"layers": [a]})).unwrap();
    let shadow = group_uid(&s, a, "layerStyles/dropShadow");
    select_row(&mut s, a, shadow);
    let before = s.copies;
    s.execute("layer.style.copy", json!({})).unwrap();
    assert_ne!(s.copies, before);
}
