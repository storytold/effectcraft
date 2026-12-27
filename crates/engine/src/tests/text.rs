//! Text animation commands: animators, properties, selectors, per-character 3D, presets (with
//! undo/redo and serde round-trips).

use effectcraft_keyframe::Value as KV;
use effectcraft_project::{GroupKind, LayerId, MaskMode, Node, Project, PropGroup};
use serde_json::json;

use crate::Session;

fn session() -> (Session, u64) {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "C", "width": 640, "height": 360, "duration": 4})).unwrap();
    let t = s.execute("layer.newText", json!({"text": "Hello World", "size": 60})).unwrap()["layer"].as_u64().unwrap();
    (s, t)
}

fn text_group(s: &Session) -> PropGroup {
    s.active_comp().unwrap().layers[0].props.sub("text").unwrap().clone()
}

fn matches(g: &PropGroup) -> Vec<String> {
    g.children.iter().map(|c| c.match_id().to_string()).collect()
}

#[test]
fn animate_text_adds_animators_with_companion_properties() {
    let (mut s, t) = session();
    let r = s.execute("layer.addTextAnimator", json!({"layer": t, "properties": ["skew", "tracking", "characterOffset"]})).unwrap();
    assert!(r["animator"].as_u64().is_some());
    let tg = text_group(&s);
    let a = tg.group("animators/#1").unwrap();
    assert_eq!(
        matches(a.sub("properties").unwrap()),
        ["skew", "skewAxis", "trackingType", "tracking", "characterAlignment", "characterRange", "characterOffset"]
    );
    assert_eq!(matches(a.sub("selectors").unwrap()), ["rangeSelector"]);
    for (k, _) in effectcraft_project::build::TEXT_ANIMATOR_KINDS.iter().filter(|(k, _)| *k != "-") {
        s.execute("layer.addTextAnimator", json!({"layer": t, "property": k})).unwrap_or_else(|e| panic!("{k}: {e}"));
    }
    assert!(s.execute("layer.addTextAnimator", json!({"layer": t, "property": "nope"})).is_err());
    s.execute("layer.addTextAnimator", json!({"layer": t, "property": "transformAll"})).unwrap();
    let tg = text_group(&s);
    let last = tg.sub("animators").unwrap().groups().last().unwrap().clone();
    assert_eq!(matches(last.sub("properties").unwrap()), ["anchor", "position", "scale", "skew", "skewAxis", "rotation", "opacity"]);
}

#[test]
fn animator_indices_count_from_1_and_say_so() {
    let (mut s, t) = session();
    let uid = s.execute("layer.addTextAnimator", json!({"layer": t, "property": "position"})).unwrap()["animator"].as_u64().unwrap();
    for (id, p) in [
        ("layer.addTextAnimatorProperty", json!({"layer": t, "animator": 0, "property": "fillHue"})),
        ("layer.addTextSelector", json!({"layer": t, "animator": 0, "kind": "wiggly"})),
    ] {
        let e = s.execute(id, p).unwrap_err().to_string();
        assert!(e.contains("no animator 0") && e.contains("1-based"), "{id}: {e}");
    }
    let r = s.execute("layer.addTextSelector", json!({"layer": t, "animator": 1, "kind": "wiggly"})).unwrap();
    assert_eq!(r["animator"].as_u64(), Some(uid));
    s.execute("layer.addTextAnimator", json!({"layer": t, "property": "opacity"})).unwrap();
    let cid = s.active_comp_id().unwrap();
    let layer = std::sync::Arc::make_mut(&mut s.project).comp_mut(cid).unwrap().layer_mut(LayerId(t)).unwrap();
    layer.props.group_mut("text/animators").unwrap().children[1].as_group_mut().unwrap().uid = 1;
    for (id, animator) in [("layer.addTextSelector", 1), ("text.addSelector", 1), ("layer.addTextSelector", 2)] {
        let r = s.execute(id, json!({"layer": t, "animator": animator, "kind": "wiggly"})).unwrap();
        assert_eq!(r["animator"].as_u64(), Some(1), "{id} animator {animator}: {r}");
    }
}

#[test]
fn add_property_and_selectors_with_undo_redo() {
    let (mut s, t) = session();
    s.execute("layer.addTextAnimator", json!({"layer": t, "property": "position"})).unwrap();
    s.execute("layer.addTextAnimatorProperty", json!({"layer": t, "animator": 1, "property": "fillHue"})).unwrap();
    assert!(s.execute("layer.addTextAnimatorProperty", json!({"layer": t, "animator": 1, "property": "bogus"})).is_err());
    for kind in ["wiggly", "expression", "range"] {
        s.execute("layer.addTextSelector", json!({"layer": t, "kind": kind})).unwrap();
    }
    assert!(s.execute("layer.addTextSelector", json!({"layer": t, "kind": "other"})).is_err());
    let tg = text_group(&s);
    let a = tg.group("animators/#1").unwrap();
    assert_eq!(matches(a.sub("properties").unwrap()), ["position", "fillHue"]);
    let sels = a.sub("selectors").unwrap();
    assert_eq!(matches(sels), ["rangeSelector", "wigglySelector", "expressionSelector", "rangeSelector"]);
    let names: Vec<&str> = sels.children.iter().map(Node::name).collect();
    assert_eq!(names, ["Range Selector 1", "Wiggly Selector 1", "Expression Selector 1", "Range Selector 2"]);
    let cid = s.active_comp_id().unwrap();
    let a1 = s.render(cid, s.time(), Default::default());
    let a2 = s.render(cid, s.time(), Default::default());
    assert_eq!(a1.data, a2.data, "wiggly text renders deterministically");
    for _ in 0..3 {
        s.execute("edit.undo", json!({})).unwrap();
    }
    assert_eq!(matches(text_group(&s).group("animators/#1/selectors").unwrap()), ["rangeSelector"]);
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(matches(text_group(&s).group("animators/#1/properties").unwrap()), ["position"]);
    for _ in 0..4 {
        s.execute("edit.redo", json!({})).unwrap();
    }
    assert_eq!(text_group(&s).group("animators/#1/selectors").unwrap().children.len(), 4);
}

#[test]
fn per_character_3d_toggles_layer_and_dimensions() {
    let (mut s, t) = session();
    s.execute("layer.addTextAnimator", json!({"layer": t, "properties": ["position", "rotation"]})).unwrap();
    s.execute("layer.enablePerChar3D", json!({"layer": t})).unwrap();
    let l = s.active_comp().unwrap().layers[0].clone();
    assert!(l.switches.three_d);
    assert_eq!(l.props.prop("text/perChar3d").unwrap().value, KV::Bool(true));
    let props = l.props.group("text/animators/#1/properties").unwrap();
    assert_eq!(props.get("position").unwrap().shown_dims, 3);
    assert_eq!(matches(props), ["position", "rotationX", "rotationY", "rotation"]);
    assert_eq!(props.get("rotation").unwrap().name, "Z Rotation");
    // New animators get 3D properties too.
    s.execute("layer.addTextAnimator", json!({"layer": t, "property": "rotation"})).unwrap();
    assert_eq!(matches(text_group(&s).group("animators/#2/properties").unwrap()), ["rotationX", "rotationY", "rotation"]);
    // Renders through the 3D path.
    s.execute("prop.set", json!({"layer": t, "path": "text/animators/#1/properties/rotationY", "value": 45})).unwrap();
    let cid = s.active_comp_id().unwrap();
    let img = s.render(cid, s.time(), Default::default());
    assert!(img.data.iter().any(|p| p[3] > 0.5));
    s.execute("edit.undo", json!({})).unwrap();
    s.execute("edit.undo", json!({})).unwrap();
    s.execute("edit.undo", json!({})).unwrap();
    let l = s.active_comp().unwrap().layers[0].clone();
    assert!(!l.switches.three_d);
    assert_eq!(matches(l.props.group("text/animators/#1/properties").unwrap()), ["position", "rotation"]);
    // Disable removes X / Y rotation again.
    s.execute("edit.redo", json!({})).unwrap();
    s.execute("layer.enablePerChar3D", json!({"layer": t, "enabled": false})).unwrap();
    let l = s.active_comp().unwrap().layers[0].clone();
    assert_eq!(matches(l.props.group("text/animators/#1/properties").unwrap()), ["position", "rotation"]);
    assert_eq!(l.props.prop("text/perChar3d").unwrap().value, KV::Bool(false));
}

#[test]
fn presets_apply_render_and_round_trip() {
    let (mut s, t) = session();
    let list = s.execute("text.presets", json!({})).unwrap();
    let ids: Vec<String> = list.as_array().unwrap().iter().map(|p| p["id"].as_str().unwrap().to_string()).collect();
    let cid = s.active_comp_id().unwrap();
    for id in &ids {
        let before = s.active_comp().unwrap().layers[0].props.group("text/animators").unwrap().children.len();
        let r = s.execute("layer.applyTextPreset", json!({"layer": t, "preset": id})).unwrap();
        assert!(!r["animators"].as_array().unwrap().is_empty(), "{id}");
        let after = s.active_comp().unwrap().layers[0].props.group("text/animators").unwrap().children.len();
        assert!(after > before, "{id}");
        s.execute("edit.undo", json!({})).unwrap();
        assert_eq!(s.active_comp().unwrap().layers[0].props.group("text/animators").unwrap().children.len(), before, "{id}");
    }
    s.execute("layer.applyTextPreset", json!({"layer": t, "preset": "Typewriter"})).unwrap();
    let opts = effectcraft_render::RenderOpts { scale: 0.5, ..Default::default() };
    let cov = |img: &effectcraft_render::Image| img.data.iter().filter(|p| p[3] > 0.5).count();
    let a = cov(&s.render(cid, effectcraft_time::Tick::from_seconds_f64(0.0), opts));
    let b = cov(&s.render(cid, effectcraft_time::Tick::from_seconds_f64(1.0), opts));
    let c = cov(&s.render(cid, effectcraft_time::Tick::from_seconds_f64(3.0), opts));
    assert!(a < b && b < c, "{a} {b} {c}");
    s.execute("edit.undo", json!({})).unwrap();
    s.execute("layer.applyTextPreset", json!({"layer": t, "preset": "typewriterCursor"})).unwrap();
    let layer = &s.active_comp().unwrap().layers[0];
    let st = layer.props.prop("text/sourceText").unwrap();
    assert!(st.has_expression(), "typewriterCursor sets sourceText expression");
    assert_eq!(layer.props.group("text/animators/#1").unwrap().prop("selectors/rangeSelector/start").unwrap().keys.len(), 2);
    s.execute("edit.undo", json!({})).unwrap();
    assert!(!s.active_comp().unwrap().layers[0].props.prop("text/sourceText").unwrap().has_expression());
    s.execute("layer.applyTextPreset", json!({"layer": t, "preset": "Typewriter"})).unwrap();
    s.execute("layer.addTextSelector", json!({"layer": t, "kind": "wiggly"})).unwrap();
    s.execute("layer.addTextSelector", json!({"layer": t, "kind": "expression"})).unwrap();
    s.execute("layer.enablePerChar3D", json!({"layer": t})).unwrap();
    let json = s.project.to_json();
    let back = Project::from_json(&json).unwrap();
    assert_eq!(*s.project, back);
    let tg = text_group(&s);
    for m in ["pathOptions", "moreOptions"] {
        assert!(tg.sub(m).is_some(), "{m}");
    }
    assert!(matches(tg.sub("pathOptions").unwrap()).contains(&"forceAlignment".to_string()));
}

#[test]
fn disabled_source_expression_warning_is_limited_to_cursor_preset() {
    let (mut s, t) = session();
    let cid = s.active_comp_id().unwrap();
    let source_text = std::sync::Arc::make_mut(&mut s.project).comp_mut(cid).unwrap().layer_mut(LayerId(t)).unwrap().props.prop_mut("text/sourceText").unwrap();
    source_text.expr = Some(effectcraft_project::Expression { text: "value".into(), enabled: false });

    let fade = s.execute("layer.applyTextPreset", json!({"layer": t, "preset": "fadeUpCharacters"})).unwrap();
    assert!(fade.get("warnings").is_none());

    let cursor = s.execute("layer.applyTextPreset", json!({"layer": t, "preset": "typewriterCursor"})).unwrap();
    assert!(
        cursor["warnings"]
            .as_array()
            .is_some_and(|warnings| { warnings.first().and_then(serde_json::Value::as_str).is_some_and(|warning| warning.contains("Enable it")) })
    );
    let source_text = s.active_comp().unwrap().layers[0].props.prop("text/sourceText").unwrap();
    let expression = source_text.expr.as_ref().unwrap();
    assert!(expression.text.starts_with("/* EffectCraft typewriter cursor animators="));
    assert!(expression.text.contains("eval(\"value\")"));
    assert!(!expression.enabled);
}

#[test]
fn cursor_preset_composes_user_expression_and_adds_animators_each_time() {
    let (mut s, t) = session();
    let cid = s.active_comp_id().unwrap();
    let layer = std::sync::Arc::make_mut(&mut s.project).comp_mut(cid).unwrap().layer_mut(LayerId(t)).unwrap();
    layer.props.prop_mut("text/sourceText").unwrap().expr = Some(effectcraft_project::Expression { text: "value + \"!\"".into(), enabled: true });

    s.execute("layer.applyTextPreset", json!({"layer": t, "preset": "typewriterCursor"})).unwrap();
    let layer = &s.active_comp().unwrap().layers[0];
    let expression = &layer.props.prop("text/sourceText").unwrap().expr.as_ref().unwrap().text;
    assert!(expression.starts_with("/* EffectCraft typewriter cursor animators="), "{expression}");
    assert!(expression.contains("source=76616c7565202b20222122"), "{expression}");
    assert!(expression.contains("eval(\"__add(value,"), "{expression}");
    assert!(expression.contains("__cursorSourceValue.__isTextStyle"), "{expression}");
    assert_eq!(layer.props.group("text/animators").unwrap().groups().count(), 2);

    s.execute("time.set", json!({"time": 1.0})).unwrap();
    let second = s.execute("layer.applyTextPreset", json!({"layer": t, "preset": "typewriterCursor"})).unwrap();
    assert_eq!(second["animators"].as_array().unwrap().len(), 2);
    let layer = &s.active_comp().unwrap().layers[0];
    let first_start = layer.props.group("text/animators/#1").unwrap().prop("selectors/rangeSelector/start").unwrap();
    let second_start = layer.props.group("text/animators/#3").unwrap().prop("selectors/rangeSelector/start").unwrap();
    assert!(first_start.keys.first().unwrap().time.seconds() < 0.01);
    assert!((second_start.keys.first().unwrap().time.seconds() - 1.0).abs() < 0.01);
    assert!((second_start.keys.last().unwrap().time.seconds() - 3.0).abs() < 0.01);
    assert_eq!(layer.props.group("text/animators").unwrap().groups().count(), 4);
    assert!(layer.props.prop("text/sourceText").unwrap().has_expression());
}

#[test]
fn cursor_preset_renames_animators_that_differ_from_its_names_only_by_case_or_spacing() {
    let (mut s, t) = session();
    s.execute("layer.addTextAnimator", json!({"layer": t, "properties": ["position"], "name": "typewriter cursor"})).unwrap();
    s.execute("layer.addTextAnimator", json!({"layer": t, "properties": ["position"], "name": "CursorColor"})).unwrap();

    s.execute("layer.applyTextPreset", json!({"layer": t, "preset": "typewriterCursor"})).unwrap();
    let layer = &s.active_comp().unwrap().layers[0];
    let names: Vec<&str> = layer.props.group("text/animators").unwrap().groups().map(|animator| animator.name.as_str()).collect();
    assert_eq!(names, ["typewriter cursor", "CursorColor", "Typewriter Cursor 2", "Cursor Color 2"]);
    let expression = &layer.props.prop("text/sourceText").unwrap().expr.as_ref().unwrap().text;
    assert!(expression.contains("var __cursorGroupNames = [\"Typewriter Cursor 2\"];"), "{expression}");
    assert!(expression.contains("animators(\"Cursor Color 2\")"), "{expression}");
    assert!(!expression.contains("animators(\"Cursor Color\")"), "{expression}");

    s.execute("layer.applyTextPreset", json!({"layer": t, "preset": "typewriterCursor"})).unwrap();
    assert_eq!(s.active_comp().unwrap().layers[0].props.group("text/animators").unwrap().groups().count(), 6);
}

#[test]
fn cursor_preset_applied_again_keeps_the_cursor_paint_the_user_set() {
    let (mut s, t) = session();
    s.execute("layer.applyTextPreset", json!({"layer": t, "preset": "typewriterCursor"})).unwrap();
    s.execute("prop.set", json!({"layer": t, "path": "text/animators/#2/properties/fillColor", "value": [0, 1, 0, 1]})).unwrap();
    s.execute("prop.set", json!({"layer": t, "path": "text/animators/#2/properties/cursorPaint", "value": 1})).unwrap();
    s.execute("prop.set", json!({"layer": t, "path": "text/animators/#2/properties/cursorStrokeWidth", "value": 7})).unwrap();

    s.execute("time.set", json!({"time": 3.0})).unwrap();
    s.execute("layer.applyTextPreset", json!({"layer": t, "preset": "typewriterCursor"})).unwrap();
    let layer = &s.active_comp().unwrap().layers[0];
    let value = |path: &str| layer.props.prop(path).unwrap().value.components();
    assert_eq!(value("text/animators/#4/properties/fillColor"), [0.0, 1.0, 0.0, 1.0]);
    assert_eq!(value("text/animators/#4/properties/cursorPaint"), [1.0]);
    assert_eq!(value("text/animators/#4/properties/cursorStrokeWidth"), [7.0]);
    // The stroke colour was not touched, so it keeps the preset's default.
    assert_eq!(value("text/animators/#4/properties/strokeColor"), value("text/animators/#2/properties/strokeColor"));
}

#[test]
fn cursor_preset_refuses_to_replace_an_edited_composed_expression() {
    let (mut s, t) = session();
    s.execute("layer.applyTextPreset", json!({"layer": t, "preset": "typewriterCursor"})).unwrap();
    let cid = s.active_comp_id().unwrap();
    let layer = std::sync::Arc::make_mut(&mut s.project).comp_mut(cid).unwrap().layer_mut(LayerId(t)).unwrap();
    layer.props.prop_mut("text/sourceText").unwrap().expr.as_mut().unwrap().text.push_str("\n// user edit");
    let animator_count = layer.props.group("text/animators").unwrap().groups().count();

    assert!(s.execute("layer.applyTextPreset", json!({"layer": t, "preset": "typewriterCursor"})).is_err());
    assert_eq!(s.active_comp().unwrap().layers[0].props.group("text/animators").unwrap().groups().count(), animator_count);
}

#[test]
fn cursor_preset_refuses_to_reapply_unverifiable_legacy_compositions() {
    let (mut s, t) = session();
    s.execute("layer.applyTextPreset", json!({"layer": t, "preset": "typewriterCursor"})).unwrap();
    let cid = s.active_comp_id().unwrap();
    let layer = std::sync::Arc::make_mut(&mut s.project).comp_mut(cid).unwrap().layer_mut(LayerId(t)).unwrap();
    let expression = &layer.props.prop("text/sourceText").unwrap().expr.as_ref().unwrap().text;
    let (marker, rest) = expression.split_once(" bindings=").unwrap();
    let (_, source) = rest.split_once(" source=").unwrap();
    let legacy_expression = format!("{marker}Typewriter Cursor,Cursor Color source={source}");
    layer.props.prop_mut("text/sourceText").unwrap().expr.as_mut().unwrap().text = legacy_expression;
    let animator_count = layer.props.group("text/animators").unwrap().groups().count();

    assert!(s.execute("layer.applyTextPreset", json!({"layer": t, "preset": "typewriterCursor"})).is_err());
    assert_eq!(s.active_comp().unwrap().layers[0].props.group("text/animators").unwrap().groups().count(), animator_count);
}

#[test]
fn cached_text_presets_keep_the_catalog_and_application_independent() {
    let expected = [
        ("typewriter", "Typewriter"),
        ("typewriterCursor", "Typewriter with Blinking Cursor"),
        ("fadeUpCharacters", "Fade Up Characters"),
        ("bounceInWords", "Bounce In Words"),
        ("trackingIn", "Tracking In"),
        ("scramble", "Scramble"),
        ("blurIn", "Blur In"),
        ("jitter", "Jitter"),
        ("dropInLines", "Drop In Lines"),
    ];
    let (mut s, layer) = session();
    let catalog = s.execute("text.presets", json!({})).unwrap();
    let mut returned = catalog.clone();
    returned[0]["name"] = json!("Edited copy");
    let project = s.project.clone();
    for _ in 0..2 {
        let names = crate::text_presets();
        assert_eq!(names.iter().map(|(id, name)| (id.as_str(), name.as_str())).collect::<Vec<_>>(), expected);
        for (id, _) in expected {
            let result = s.execute("layer.applyTextPreset", json!({"layer": layer, "preset": id})).unwrap();
            assert!(!result["animators"].as_array().unwrap().is_empty(), "{id}");
            s.execute("edit.undo", json!({})).unwrap();
            assert_eq!(s.project, project, "{id}: undo restores the document");
        }
        assert_eq!(s.execute("text.presets", json!({})).unwrap(), catalog);
    }
}

#[test]
fn menus_have_text_animation_entries() {
    let (s, _) = session();
    let spec = crate::commands::find("layer.enablePerChar3D").unwrap();
    assert!(spec.menu.is_empty(), "placed by the engine menu tree");
    let entries = crate::menus::entries();
    let ids: Vec<String> = crate::text_presets().into_iter().map(|p| p.0).collect();
    for (_, e) in entries.iter().filter(|(_, e)| e.command == "layer.applyTextPreset") {
        assert!(ids.iter().any(|i| e.params["preset"] == i.as_str()), "{:?}", e.params);
    }
    assert!(s.is_enabled("layer.enablePerChar3D"));
    assert!(!s.is_enabled("layer.addTextSelector"), "needs an animator");
}

/// Duplicate with a Range Selector selected under a text animator copies the selector, not the
/// whole text layer (#1665); a selected animator is copied the same way.
#[test]
fn duplicate_copies_selected_text_selector_not_the_layer() {
    let (mut s, t) = session();
    s.execute("layer.addTextAnimator", json!({"layer": t, "properties": ["tracking"]})).unwrap();
    let anims = |s: &Session| s.active_comp().unwrap().layer(LayerId(t)).unwrap().props.group("text/animators").unwrap().clone();
    let selectors = |s: &Session| -> Vec<u64> { anims(s).groups().next().unwrap().sub("selectors").unwrap().groups().map(|g| g.uid).collect() };
    let sel = selectors(&s)[0];

    s.execute("prop.select", json!({"layer": t, "prop": sel, "selectKeys": false})).unwrap();
    s.execute("edit.duplicate", json!({})).unwrap();
    assert_eq!(s.active_comp().unwrap().layers.len(), 1, "no second text layer");
    assert_eq!(selectors(&s).len(), 2, "the selector is copied");
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(selectors(&s), vec![sel]);

    let anim = anims(&s).groups().next().unwrap().uid;
    s.execute("prop.select", json!({"layer": t, "prop": anim, "selectKeys": false})).unwrap();
    s.execute("edit.duplicate", json!({})).unwrap();
    assert_eq!(s.active_comp().unwrap().layers.len(), 1);
    assert_eq!(anims(&s).groups().count(), 2, "the animator is copied");
}

/// A Range Selector's Start and End stop at 0–100 % and its Offset at ±100 % with Units =
/// Percentage, as in After Effects; with Units = Index they count characters and aren't capped.
/// Line Anchor stops at 0–100 %; Scale, an uncapped percentage, doesn't.
#[test]
fn range_selector_and_line_anchor_percentages_are_capped() {
    let (mut s, t) = session();
    s.execute("layer.addTextAnimator", json!({"layer": t, "properties": ["lineAnchor", "scale"]})).unwrap();
    let sel = "text/animators/#1/selectors/#1";
    let set = |s: &mut Session, path: &str, v: f64| -> f64 {
        s.execute("prop.set", json!({"layer": t, "path": path, "value": v})).unwrap().as_f64().unwrap_or(f64::NAN)
    };
    let start = format!("{sel}/start");
    let end = format!("{sel}/end");
    let offset = format!("{sel}/offset");
    assert_eq!(set(&mut s, &start, 150.0), 100.0);
    assert_eq!(set(&mut s, &start, -20.0), 0.0);
    assert_eq!(set(&mut s, &end, 250.0), 100.0);
    assert_eq!(set(&mut s, &offset, 180.0), 100.0);
    assert_eq!(set(&mut s, &offset, -180.0), -100.0);
    assert_eq!(set(&mut s, &offset, -40.0), -40.0);
    assert_eq!(set(&mut s, "text/animators/#1/properties/lineAnchor", 120.0), 100.0);
    let scale = s.execute("prop.set", json!({"layer": t, "path": "text/animators/#1/properties/scale", "value": [300, 300, 300]})).unwrap();
    assert_eq!(scale, json!([300.0, 300.0, 300.0]), "Scale is not capped");
    // Units = Index: Start and End count characters.
    s.execute("prop.set", json!({"layer": t, "path": format!("{sel}/advanced/units"), "value": 1})).unwrap();
    assert_eq!(set(&mut s, &end, 150.0), 150.0);
}

/// Scrubbing one of several selected capped-percentage keys moves the others by the requested
/// change, each clamped on its own: 95 and 20, scrubbed up by 20, end at 100 and 40, not 100 and 25.
#[test]
fn selected_capped_percentage_keys_move_by_the_requested_delta() {
    let (mut s, t) = session();
    s.execute("layer.addTextAnimator", json!({"layer": t, "properties": ["lineAnchor"]})).unwrap();
    let end = "text/animators/#1/selectors/#1/end";
    s.execute("prop.addKey", json!({"layer": t, "path": end, "time": 1.0, "value": 95})).unwrap();
    s.execute("prop.addKey", json!({"layer": t, "path": end, "time": 2.0, "value": 20})).unwrap();
    s.execute("prop.select", json!({"layer": t, "path": end})).unwrap();
    s.execute("time.set", json!({"time": 1.0})).unwrap();
    let shown = s.execute("prop.set", json!({"layer": t, "path": end, "value": 115, "editAllSelected": true})).unwrap();
    assert_eq!(shown.as_f64(), Some(100.0), "the edited key stops at the cap");
    let keys = s.execute("prop.get", json!({"layer": t, "path": end})).unwrap()["keys"].clone();
    let stored: Vec<f64> = keys.as_array().unwrap().iter().filter_map(|k| k["value"].as_f64()).collect();
    assert_eq!(stored.first(), Some(&100.0), "the edited key stops at the cap");
    assert_eq!(stored.get(1), Some(&40.0), "the other key takes the requested +20, not the clamped +5");
}

/// A text layer with two closed masks, both in the default Add mode.
fn text_with_two_closed_masks() -> (Session, u64) {
    let (mut s, t) = session();
    let ring = json!([[0, -100], [100, 0], [0, 100], [-100, 0]]);
    s.execute("mask.new", json!({"layer": t, "vertices": ring, "closed": true})).unwrap();
    s.execute("mask.new", json!({"layer": t, "vertices": ring, "closed": true})).unwrap();
    (s, t)
}

fn mask_modes(s: &Session, t: u64) -> Vec<MaskMode> {
    let l = s.active_comp().unwrap().layer(LayerId(t)).unwrap();
    l.masks()
        .unwrap()
        .groups()
        .map(|g| match g.kind {
            GroupKind::Mask { mode, .. } => mode,
            _ => panic!("not a mask"),
        })
        .collect()
}

#[test]
fn a_mask_chosen_as_the_text_path_stops_clipping_the_text() {
    let (mut s, t) = text_with_two_closed_masks();
    let modes = |s: &Session| mask_modes(s, t);
    let path = |s: &Session| text_group(s).prop("pathOptions/path").unwrap().value.as_enum();
    assert_eq!(modes(&s), [MaskMode::Add, MaskMode::Add]);

    s.execute("prop.set", json!({"layer": t, "path": "text/pathOptions/path", "value": 2})).unwrap();
    assert_eq!(modes(&s), [MaskMode::Add, MaskMode::None], "the chosen mask stops clipping, the other is untouched");

    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!((path(&s), modes(&s)), (0, vec![MaskMode::Add, MaskMode::Add]), "one undo step restores both");
    s.execute("edit.redo", json!({})).unwrap();

    s.execute("prop.set", json!({"layer": t, "path": "text/pathOptions/path", "value": 0})).unwrap();
    assert_eq!(modes(&s), [MaskMode::Add, MaskMode::None], "back to no path leaves the mask as it is");
}

#[test]
fn unrelated_property_edits_leave_mask_modes_alone() {
    let (mut s, t) = text_with_two_closed_masks();
    // Values that would read as a mask index if the edit were mistaken for the Path choice.
    let unrelated = |s: &mut Session| {
        s.execute("prop.set", json!({"layer": t, "path": "text/pathOptions/firstMargin", "value": 2})).unwrap();
        s.execute("prop.set", json!({"layer": t, "path": "transform/opacity", "value": 1})).unwrap();
    };
    unrelated(&mut s);
    assert_eq!(mask_modes(&s, t), [MaskMode::Add, MaskMode::Add], "no mask is the text's path");

    // With Mask 2 as the path and switched back to Add by hand, later edits keep the user's mode.
    s.execute("prop.set", json!({"layer": t, "path": "text/pathOptions/path", "value": 2})).unwrap();
    s.execute("layer.mask.mode", json!({"layer": t, "mode": "Add"})).unwrap();
    unrelated(&mut s);
    assert_eq!(mask_modes(&s, t), [MaskMode::Add, MaskMode::Add], "only a change of Path switches a mask to None");
}
