//! A command that names its composition with `comp` does there what it does when that composition is
//! the active one: with `time` left out, it acts at that composition's current time.

use effectcraft_keyframe::Value as KV;
use effectcraft_project::{ItemId, LayerId, Property};
use serde_json::{Value, json};

use crate::{Session, VertexRef};

const GROUP: &str = "contents/group/contents";

struct Scene {
    s: Session,
    /// The composition the layers are added to.
    comp: u64,
}

impl Scene {
    fn run(&mut self, command: &str, params: Value) -> Value {
        self.s.execute_checked(command, params.clone()).unwrap_or_else(|e| panic!("{command} {params}: {e}"))
    }

    fn comp(&mut self, name: &str) -> u64 {
        self.comp = self.run("comp.new", json!({"name": name, "width": 64, "height": 64, "frameRate": 30, "duration": 4}))["comp"].as_u64().unwrap();
        self.comp
    }

    fn layer(&mut self, command: &str, params: Value) -> u64 {
        self.run(command, params)["layer"].as_u64().unwrap()
    }

    fn solid(&mut self, size: u32) -> u64 {
        self.layer("layer.newSolid", json!({"color": "#ff8800", "width": size, "height": size}))
    }

    fn prop(&self, layer: u64, path: &str) -> &Property {
        let l = self.s.project.comp(ItemId(self.comp)).unwrap().layer(LayerId(layer)).unwrap();
        l.props.prop(path).unwrap_or_else(|| panic!("no {path}"))
    }

    fn group(&self, layer: u64, path: &str) -> u64 {
        self.s.project.comp(ItemId(self.comp)).unwrap().layer(LayerId(layer)).unwrap().props.group(path).unwrap().uid
    }

    /// Keys the property at 0 and 4 s.
    fn animate(&mut self, layer: u64, path: &str, from: Value, to: Value) {
        for (time, value) in [(0, from), (4, to)] {
            self.run("prop.addKey", json!({"layer": layer, "path": path, "time": time, "value": value}));
        }
    }

    /// Keys the property at 0 and 4 s with the value it has.
    fn hold(&mut self, layer: u64, path: &str) {
        let value = serde_json::to_value(&self.prop(layer, path).value).unwrap();
        self.animate(layer, path, value.clone(), value);
    }
}

/// Composition A, in which almost everything moves, composition B, and commands for A.
fn scene() -> (Session, u64, u64, Vec<(&'static str, Value)>) {
    let mut a = Scene { s: Session::default(), comp: 0 };
    let plain = a.comp("Plain");
    let nested = a.comp("Nested");
    let inner = a.solid(16);
    a.animate(inner, "transform/position", json!([10, 10]), json!([50, 50]));
    let control = a.run("essential.addProperty", json!({"comp": nested, "layer": inner, "path": "transform/opacity"}))["controls"][0].as_u64().unwrap();

    let comp = a.comp("A");
    let solid = a.solid(20);
    a.animate(solid, "transform/position", json!([10, 10]), json!([50, 30]));
    a.animate(solid, "transform/scale", json!([100, 100]), json!([200, 200]));
    a.animate(solid, "transform/opacity", json!(100), json!(0));
    a.run("effect.apply", json!({"effect": "Gaussian Blur", "layers": [solid]}));
    a.animate(solid, "effects/#1/blurriness", json!(1), json!(9));
    let others = [20, 50].map(|x| {
        let l = a.solid(6);
        a.animate(l, "transform/position", json!([x, 10]), json!([x - 9, 30]));
        l
    });
    let parent = a.layer("layer.newNull", json!({}));
    a.animate(parent, "transform/position", json!([0, 0]), json!([40, 8]));
    a.animate(parent, "transform/rotation", json!(0), json!(90));
    let child = a.solid(6);
    a.run("layer.setParent", json!({"layers": [child], "parent": parent, "compensate": false}));
    let text = a.layer("layer.newText", json!({"text": "one"}));
    a.animate(text, "text/sourceText", json!("one"), json!("three"));
    a.run("prop.addKey", json!({"layer": text, "path": "text/sourceText", "time": 2, "value": "two"}));
    a.animate(text, "transform/anchor", json!([0, 0]), json!([9, 9]));
    let shape = a.layer("layer.newShape", json!({"kind": "rect", "size": [20, 10], "fill": "#ff0000", "stroke": "#0000ff", "strokeWidth": 2}));
    a.animate(shape, &format!("{GROUP}/rect/size"), json!([20, 10]), json!([40, 30]));
    a.animate(shape, &format!("{GROUP}/fill/color"), json!([1, 0, 0]), json!([0, 1, 0]));
    a.animate(shape, &format!("{GROUP}/stroke/color"), json!([0, 0, 1]), json!([1, 1, 1]));
    a.animate(shape, &format!("{GROUP}/stroke/taper/startWidth"), json!(100), json!(20));
    a.animate(shape, &format!("{GROUP}/stroke/wave/amount"), json!(10), json!(20));
    let (rect, stroke) = (a.group(shape, &format!("{GROUP}/rect")), a.group(shape, &format!("{GROUP}/stroke")));
    let precomp = a.layer("layer.addItem", json!({"item": nested}));
    a.run("effect.apply", json!({"effect": "Fill", "layers": [precomp]}));
    a.run("track.new", json!({"layer": precomp}));
    a.animate(precomp, "motionTrackers/tracker/trackPoint/featureCenter", json!([10, 10]), json!([50, 50]));
    a.animate(precomp, &format!("essential/eg{control}"), json!(100), json!(20));
    let camera = a.layer("layer.newCamera", json!({"preset": "50mm"}));
    a.animate(camera, "transform/position", json!([32, 32, -200]), json!([0, 0, -300]));
    a.animate(camera, "cameraOptions/zoom", json!(100), json!(300));
    a.animate(camera, "cameraOptions/focusDistance", json!(100), json!(300));
    let light = a.layer("layer.newLight", json!({"kind": "Point"}));
    a.animate(light, "lightOptions/intensity", json!(100), json!(20));
    let [mask, rounded] = ["rect", "rounded"].map(|kind| {
        let l = a.solid(30);
        a.run("layer.addMask", json!({"layer": l, "shape": kind, "rect": [5, 5, 20, 20]}));
        a.hold(l, "masks/mask/path");
        l
    });
    a.run("mask.featherPoint.add", json!({"layer": mask, "mask": 1, "segment": 1, "t": 0.5, "radius": 5}));
    a.run("effect.apply", json!({"effect": "Liquify", "layers": [rounded]}));
    a.animate(rounded, "effects/#1/distortionMesh", json!(""), json!(""));
    a.animate(rounded, "materialOptions/ambient", json!(100), json!(20));
    a.run("layer.style.add", json!({"layers": [rounded], "style": "dropShadow"}));
    a.animate(rounded, "layerStyles/blendingOptions/globalLightAngle", json!(0), json!(90));
    // A grid that is too fine at the end. It isn't shown: it would only take time to draw.
    let grid = a.solid(6);
    a.run("effect.apply", json!({"effect": "Particle Playground", "layers": [grid]}));
    for side in ["particlesAcross", "particlesDown"] {
        a.animate(grid, &format!("effects/#1/grid/{side}"), json!(1), json!(900));
    }
    a.run("layer.setSwitch", json!({"layers": [grid], "switch": "video", "value": false}));
    a.run("time.set", json!({"time": 2}));
    a.run("layer.setText", json!({"layer": text, "font": "Noto Sans JP"}));
    a.run("time.set", json!({"time": 4}));
    a.run("path.freeTransform", json!({"layer": mask, "mask": 1, "offset": [8, 0]}));
    a.run("mask.featherPoint.set", json!({"layer": mask, "mask": 1, "index": 0, "radius": 9}));
    // For `keys.paste` and `anim.applyPreset`.
    a.run("keys.select", json!({"keys": [{"layer": mask, "path": "masks/mask/path", "time": 0}]}));
    a.run("keys.copy", json!({}));
    let rotation = a.prop(parent, "transform/rotation");
    let rotation = json!({"path": "transform/rotation", "value": rotation.value, "keys": rotation.keys});
    let preset = json!({"effectcraftAnimationPreset": 4, "properties": [rotation]});
    a.run("prefs.set", json!({"key": "general.createLayersAtCompStart", "value": false}));

    let cases = vec![
        ("comp.addMarker", json!({})),
        ("comp.setPosterTime", json!({})),
        ("comp.workArea", json!({"set": "begin"})),
        ("comp.responsiveTime", json!({"op": "intro"})),
        ("comp.cropToLayerBounds", json!({"layers": [solid]})),
        ("markers.set", json!({"new": true})),
        ("scopes.analyze", json!({})),
        ("contentFill.set", json!({"referenceLayer": solid})),
        ("layer.addItem", json!({"item": plain})),
        ("layer.addMarker", json!({"layers": [solid]})),
        ("layer.setTransform", json!({"layers": [solid], "prop": "opacity", "value": 50})),
        ("layer.transform", json!({"layers": [solid], "op": "center"})),
        ("layer.align", json!({"layers": [solid], "edge": "left"})),
        ("layer.distribute", json!({"layers": [solid, others[0], others[1]], "mode": "left"})),
        ("layer.nudge", json!({"layers": [solid, child], "x": 5})),
        ("layer.centerAnchor", json!({"layers": [text]})),
        ("layer.setParent", json!({"layers": [solid], "parent": parent})),
        ("edit.clear", json!({"layers": [parent]})),
        ("layer.timeStretch", json!({"layers": [solid], "percent": 50, "hold": "current"})),
        ("layer.stretchInToTime", json!({"layers": [solid]})),
        ("layer.freezeFrame", json!({"layers": [precomp]})),
        ("essential.instance", json!({"layer": precomp})),
        ("layer.autoTrace", json!({"layer": precomp})),
        ("layer.setText", json!({"layer": text, "text": "x"})),
        ("layer.rename", json!({"layer": text, "name": ""})),
        ("layer.settings", json!({"layer": text, "name": ""})),
        ("layer.applyTextPreset", json!({"layer": text, "preset": "typewriter"})),
        ("text.animatorFontAxes", json!({"layer": text})),
        ("layer.create", json!({"layers": [text], "op": "shapesFromText"})),
        ("anim.applyBuiltinPreset", json!({"layers": [child], "preset": "Fade In"})),
        ("anim.applyPreset", json!({"layers": [child], "preset": preset})),
        ("keys.paste", json!({"layers": [rounded]})),
        ("keys.paste", json!({"layers": [child], "path": "transform/position"})),
        ("motion.sketch", json!({"layer": solid, "points": [[0, 0], [10, 10]]})),
        ("layer.cameraSettings", json!({"layer": camera, "zoom": 500})),
        ("layer.resetCameraPose", json!({"layer": camera})),
        ("camera.setFocusToLayer", json!({"camera": camera, "layer": solid})),
        ("layer.lightSettings", json!({"layer": light, "intensity": 50})),
        ("layer.style.globalLight", json!({"angle": 45})),
        ("material.set", json!({"layers": [rounded], "ambient": 50})),
        ("effect.reset", json!({"layer": solid, "effect": 1})),
        ("effect.pickColor", json!({"layer": precomp, "effect": 1, "param": "color", "x": 20, "y": 20})),
        ("effect.warning", json!({"layer": grid, "effect": 1})),
        ("liquify.stroke", json!({"layer": rounded, "points": [[2, 2], [5, 5]]})),
        ("paint.stroke", json!({"layer": child, "points": [[2, 2], [5, 5]]})),
        ("puppet.addPin", json!({"layer": child, "position": [3, 3]})),
        ("shape.stroke.taper", json!({"layer": shape, "prop": stroke, "startWidth": 50})),
        ("shape.stroke.wave", json!({"layer": shape, "prop": stroke, "amount": 50})),
        ("shape.fillStroke", json!({"layers": [shape], "stroke": "#ff0000"})),
        ("shape.fillStroke", json!({"layers": [shape]})),
        ("path.convertToBezier", json!({"layer": shape, "items": [rect]})),
        ("path.freeTransform", json!({"layer": mask, "mask": 1, "offset": [5, 0]})),
        ("mask.setVertex", json!({"layer": mask, "mask": 1, "index": 0, "point": [1, 1]})),
        ("mask.setRoundness", json!({"layer": rounded, "mask": 1, "roundness": 2})),
        ("mask.featherPoint.list", json!({"layer": mask, "mask": 1})),
        ("track.status", json!({"layer": precomp})),
        ("track.mask", json!({"layer": mask, "mask": 1, "wait": true})),
        ("track.analyze", json!({"layer": precomp, "wait": true})),
    ];
    let b = a.comp("B");
    (a.s, comp, b, cases)
}

#[test]
fn an_omitted_time_is_that_of_the_composition_the_command_names() {
    let (mut s, a, b, cases) = scene();
    // Every command is undone again below. The scene took more steps than are kept.
    s.history.undo.clear();
    let mut on = Scene { s, comp: a };
    let mut wrong = vec![];
    for (command, mut params) in cases {
        params["comp"] = json!(a);
        // What the command does while `active` is shown, with A at `time` and B at 3 s.
        let mut result = |active: u64, time: u32| {
            for (comp, time) in [(b, 3), (a, time)] {
                on.run("comp.open", json!({"comp": comp}));
                on.run("time.set", json!({"time": time}));
            }
            on.run("comp.open", json!({"comp": active}));
            let reply = on.s.execute_checked(command, params.clone()).map_err(|e| e.to_string());
            let project = serde_json::to_value(&*on.s.project).unwrap();
            while !on.s.history.undo.is_empty() {
                on.run("edit.undo", json!({}));
            }
            (reply, project)
        };
        let expected = result(a, 1);
        assert!(expected.0.is_ok() && result(a, 3) != expected, "{command} works, and depends on the time: {:?}", expected.0);
        if result(b, 1) != expected {
            wrong.push(command);
        }
    }
    assert!(wrong.is_empty(), "not as in the active composition: {wrong:?}");
}

#[test]
fn a_first_vertex_is_set_in_the_composition_the_command_names() {
    let mut a = Scene { s: Session::default(), comp: 0 };
    let comp = a.comp("A");
    let solid = a.solid(30);
    a.run("layer.addMask", json!({"layer": solid, "shape": "rect", "rect": [5, 5, 20, 20]}));
    let mask = a.group(solid, "masks/mask");
    // At 4 s, where the other composition stands, the path has lost its fourth vertex.
    let KV::Path(rect) = a.prop(solid, "masks/mask/path").value.clone() else { panic!("no path") };
    let mut triangle = rect.clone();
    triangle.vertices.pop();
    triangle.in_tangents.pop();
    triangle.out_tangents.pop();
    a.animate(solid, "masks/mask/path", json!(KV::Path(rect.clone())), json!(KV::Path(triangle)));
    a.run("mask.selectVertices", json!({"vertices": [{"layer": solid, "mask": mask, "index": 1}]}));
    a.run("comp.new", json!({"name": "B", "duration": 9}));
    a.run("time.set", json!({"time": 5}));
    a.run("path.setFirstVertex", json!({"comp": comp, "layer": solid, "mask": mask, "index": 3}));
    assert!(a.s.state.selected_vertices.is_empty(), "nothing is selected in the active composition");
    let KV::Path(path) = &a.prop(solid, "masks/mask/path").keys[0].value else { panic!("no path") };
    let mut expected = rect.vertices;
    expected.rotate_left(3);
    assert_eq!(path.vertices, expected);
    // As in the active composition, the new first vertex is the selected one. Vertex 1 is another corner now.
    a.run("comp.open", json!({"comp": comp}));
    assert_eq!(a.s.state.selected_vertices, [VertexRef { layer: LayerId(solid), mask, index: 0 }]);
}
