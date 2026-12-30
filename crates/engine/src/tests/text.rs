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

/// Pixels of the frame at the current time that are more than half covered.
fn covered(s: &Session) -> usize {
    let cid = s.active_comp_id().unwrap();
    s.render(cid, s.time(), Default::default()).data.iter().filter(|p| p[3] > 0.5).count()
}

/// `layer.setTextBackground`: one call puts a box behind the text, off keeps its settings, and
/// each step is one undo step. It needs no selection when it is given the layer.
#[test]
fn text_background_command_shows_hides_and_undoes() {
    let (mut s, t) = session();
    s.execute("edit.deselectAll", json!({})).unwrap();
    let cid = s.active_comp_id().unwrap();
    let before = s.render(cid, s.time(), Default::default());
    let letters = covered(&s);
    let r = s.execute("layer.setTextBackground", json!({"layer": t})).unwrap();
    assert_eq!(r["background"], json!(true), "{r}");
    assert!(r.get("notDrawn").is_none(), "{r}");
    let uid = r["group"].as_u64().unwrap();
    let tg = text_group(&s);
    let ids = matches(&tg);
    let at = ids.iter().position(|m| m == "background").expect("the text has a Background group");
    assert_eq!(ids.get(at + 1).map(String::as_str), Some("animators"), "just before the animators: {ids:?}");
    assert_eq!(tg.sub("background").unwrap().uid, uid);
    let shown = covered(&s);
    assert!(shown > letters * 2, "the box covers more than the letters did: {letters} → {shown}");
    // Off: the picture is the one without a box, and the group stays with its settings.
    let r = s.execute("layer.setTextBackground", json!({"layer": t, "enabled": false})).unwrap();
    assert_eq!((r["background"].clone(), r["group"].as_u64()), (json!(false), Some(uid)), "{r}");
    assert!(s.render(cid, s.time(), Default::default()).data == before.data, "off: the frame from before the box");
    assert!(text_group(&s).sub("background").is_some());
    // Toggle turns it on again, with the same group.
    let r = s.execute("layer.setTextBackground", json!({"layer": t, "toggle": true})).unwrap();
    assert_eq!((r["background"].clone(), r["group"].as_u64()), (json!(true), Some(uid)), "{r}");
    assert_eq!(covered(&s), shown);
    assert_eq!(matches(&text_group(&s)).iter().filter(|m| *m == "background").count(), 1);
    // Three steps, three undos; redo brings the box back.
    s.execute("edit.undo", json!({})).unwrap();
    assert!(s.render(cid, s.time(), Default::default()).data == before.data);
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(covered(&s), shown);
    s.execute("edit.undo", json!({})).unwrap();
    assert!(text_group(&s).sub("background").is_none(), "the first undo of all takes the group out");
    assert!(s.render(cid, s.time(), Default::default()).data == before.data);
    s.execute("edit.redo", json!({})).unwrap();
    assert_eq!(covered(&s), shown);
    // Where a straight box would be wrong the command says so, and nothing is drawn.
    s.execute("layer.setTextBackground", json!({"layer": t, "enabled": false})).unwrap();
    s.execute("layer.enablePerChar3D", json!({"layer": t})).unwrap();
    let per_char = s.render(cid, s.time(), Default::default());
    let r = s.execute("layer.setTextBackground", json!({"layer": t})).unwrap();
    assert_eq!(r["background"], json!(true), "{r}");
    assert!(r["notDrawn"].as_str().is_some_and(|why| !why.is_empty()), "{r}");
    assert!(s.render(cid, s.time(), Default::default()).data == per_char.data);
}

/// A Background with a changed value and keys is in the saved project and reads back equal.
/// With `EC_SNAPSHOT_DIR` set, the saved project is also written there as
/// `text-background.ecproj` (to try in another build of the app).
#[test]
fn text_background_survives_save_and_load() {
    let (mut s, t) = session();
    s.execute("layer.setTextBackground", json!({"layer": t})).unwrap();
    s.execute("prop.set", json!({"layer": t, "path": "text/background/paddingX", "value": 30})).unwrap();
    s.execute("prop.addKey", json!({"layer": t, "path": "text/background/opacity", "time": 0, "value": 20})).unwrap();
    s.execute("prop.addKey", json!({"layer": t, "path": "text/background/opacity", "time": 1, "value": 90})).unwrap();
    let text = s.project.to_file_json().unwrap();
    assert!(text.split_whitespace().collect::<String>().contains("\"match\":\"background\""), "the file holds the group");
    let back = Project::from_json(&text).unwrap();
    let cid = s.active_comp_id().unwrap();
    let group = |p: &Project| p.comp(cid).unwrap().layer(LayerId(t)).unwrap().props.group("text/background").cloned().expect("a Background group");
    let (saved, loaded) = (group(&s.project), group(&back));
    assert_eq!(saved, loaded);
    assert_eq!(loaded.get("paddingX").unwrap().value, KV::Scalar(30.0));
    let keys: Vec<f64> = loaded.get("opacity").unwrap().keys.iter().map(|k| k.value.as_f64()).collect();
    assert_eq!(keys, [20.0, 90.0]);
    // The loaded project draws the same frame.
    let again = Session { project: back.into(), ..Default::default() };
    assert!(again.render(cid, s.time(), Default::default()).data == s.render(cid, s.time(), Default::default()).data);
    if let Ok(dir) = std::env::var("EC_SNAPSHOT_DIR") {
        std::fs::write(std::path::Path::new(&dir).join("text-background.ecproj"), &text).unwrap();
    }
}

/// Pixels of the frame at comp time `t` (seconds) that are more than half covered.
fn covered_at(s: &Session, t: f64) -> usize {
    let cid = s.active_comp_id().unwrap();
    s.render(cid, effectcraft_time::Tick::from_seconds_f64(t), Default::default()).data.iter().filter(|p| p[3] > 0.5).count()
}

/// Rule 14: what the command refuses, with nothing changed.
#[test]
fn text_background_refuses_wrong_layers_and_params() {
    let (mut s, t) = session();
    let solid = s.execute("layer.newSolid", json!({"name": "Solid", "width": 100, "height": 100})).unwrap()["layer"].as_u64().unwrap();
    let e = s.execute("layer.setTextBackground", json!({"layer": solid})).unwrap_err().to_string();
    assert!(e.contains("not a text layer"), "{e}");
    for extra in ["enabled", "toggle"] {
        let mut p = json!({"layer": t, "remove": true});
        p[extra] = json!(true);
        let e = s.execute("layer.setTextBackground", p).unwrap_err().to_string();
        assert!(e.contains("remove") && e.contains(extra), "{e}");
    }
    // Agents and scripts: a parameter the command does not know is refused, not ignored.
    let e = s.execute_checked("layer.setTextBackground", json!({"layer": t, "padding": 20})).unwrap_err().to_string();
    assert!(e.contains("unknown parameter") && e.contains("`padding`"), "{e}");
    let spec = crate::cmd::command_specs().iter().find(|c| c.id == "layer.setTextBackground").unwrap();
    for k in ["layer", "enabled", "toggle", "remove"] {
        assert!(crate::cmd::accepted_params(spec.params).is_some_and(|a| a.iter().any(|p| p == k)), "{k} in {}", spec.params);
    }
    let comp = s.active_comp().unwrap();
    assert!(comp.layers.iter().all(|l| l.props.group("text/background").is_none()), "a refused call adds nothing");
}

/// Rule 13: Remove takes the group out of the layer and of the saved project; undo brings it back.
#[test]
fn text_background_remove_takes_it_out_of_the_file() {
    let (mut s, t) = session();
    let in_file = |s: &Session| s.project.to_file_json().unwrap().split_whitespace().collect::<String>().contains("\"match\":\"background\"");
    let letters = covered_at(&s, 0.0);
    // Remove on a layer that has none: nothing to do, and no undo step.
    let r = s.execute("layer.setTextBackground", json!({"layer": t, "remove": true})).unwrap();
    assert_eq!((r["background"].clone(), r["group"].clone()), (json!(false), json!(null)), "{r}");
    s.execute("layer.setTextBackground", json!({"layer": t})).unwrap();
    s.execute("prop.set", json!({"layer": t, "path": "text/background/paddingX", "value": 44})).unwrap();
    let kept = text_group(&s).sub("background").unwrap().clone();
    assert!(in_file(&s));
    let r = s.execute("layer.setTextBackground", json!({"layer": t, "remove": true})).unwrap();
    assert_eq!((r["background"].clone(), r["group"].clone()), (json!(false), json!(null)), "{r}");
    assert!(text_group(&s).sub("background").is_none());
    assert!(!in_file(&s), "the saved project no longer holds the group");
    assert_eq!(covered_at(&s, 0.0), letters);
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(text_group(&s).sub("background"), Some(&kept), "undo brings the group back with its values");
    assert!(covered_at(&s, 0.0) > letters);
}

/// Rule 12: the numbers take typed values, keys and time like any property; Show and Fit To take
/// no keys. Rule 8: the box follows Source Text keys over time.
#[test]
fn text_background_values_keyframe_through_prop_commands() {
    let (mut s, t) = session();
    // (Left in the frame, so a longer text still fits.)
    s.execute("prop.set", json!({"layer": t, "path": "transform/position", "value": [70, 180, 0]})).unwrap();
    let letters = covered_at(&s, 0.0);
    s.execute("layer.setTextBackground", json!({"layer": t})).unwrap();
    let narrow = covered_at(&s, 0.0);
    s.execute("prop.set", json!({"layer": t, "path": "text/background/paddingX", "value": 60})).unwrap();
    let wide = covered_at(&s, 0.0);
    assert!(wide > narrow + 1000, "more Padding X, a wider box: {narrow} → {wide}");
    // A typed number stops at the property's range.
    s.execute("prop.set", json!({"layer": t, "path": "text/background/paddingX", "value": 5000})).unwrap();
    let stored = s.execute("prop.get", json!({"layer": t, "path": "text/background/paddingX"})).unwrap()["value"].as_f64().unwrap();
    assert!(stored > 60.0 && stored < 5000.0, "{stored}");
    s.execute("prop.set", json!({"layer": t, "path": "text/background/paddingX", "value": 60})).unwrap();
    // Opacity keys 0 → 75 (the default) over a second: no box at first, the same box as before
    // at the end, and more of it covered half-way through than at the start.
    s.execute("prop.addKey", json!({"layer": t, "path": "text/background/opacity", "time": 0, "value": 0})).unwrap();
    s.execute("prop.addKey", json!({"layer": t, "path": "text/background/opacity", "time": 1, "value": 75})).unwrap();
    assert_eq!(covered_at(&s, 0.0), letters, "Opacity 0 draws nothing");
    assert_eq!(covered_at(&s, 1.0), wide);
    let cid = s.active_comp_id().unwrap();
    let alpha = |t: f64| s.render(cid, effectcraft_time::Tick::from_seconds_f64(t), Default::default()).data.iter().map(|p| f64::from(p[3])).sum::<f64>();
    assert!(alpha(0.0) < alpha(0.5) && alpha(0.5) < alpha(1.0), "Opacity rises with its keys");
    // Source Text keys: the box is as long as the text at each time.
    s.execute("prop.addKey", json!({"layer": t, "path": "text/sourceText", "time": 2, "value": "Hi"})).unwrap();
    s.execute("prop.addKey", json!({"layer": t, "path": "text/sourceText", "time": 3, "value": "Hello World too"})).unwrap();
    let (short, long) = (covered_at(&s, 2.5), covered_at(&s, 3.5));
    assert!(short + 2000 < wide && long > wide + 2000, "the box follows the text over time: {short}, {wide}, {long}");
    // Show and Fit To are fixed choices.
    for m in ["enabled", "fit"] {
        let path = format!("text/background/{m}");
        let e = s.execute("prop.toggleAnimation", json!({"layer": t, "path": path})).unwrap_err().to_string();
        assert!(e.contains("can't be animated"), "{m}: {e}");
        assert!(s.execute("prop.addKey", json!({"layer": t, "path": path, "time": 1})).is_err(), "{m}");
    }
    // Fit To is set like any pop-up.
    s.execute("prop.set", json!({"layer": t, "path": "text/background/fit", "value": 1})).unwrap();
    assert_eq!(text_group(&s).prop("background/fit").unwrap().value, KV::Enum(1));
}

/// Rule 11: the box is part of the layer's picture, so it turns with the layer in 3D and stays
/// around the letters.
#[test]
fn text_background_follows_the_layer_in_3d() {
    let (mut s, t) = session();
    s.execute("prop.set", json!({"layer": t, "path": "transform/position", "value": [200, 200, 0]})).unwrap();
    s.execute("layer.setTextBackground", json!({"layer": t})).unwrap();
    s.execute("prop.set", json!({"layer": t, "path": "text/background/color", "value": [1, 0, 0, 1]})).unwrap();
    s.execute("prop.set", json!({"layer": t, "path": "text/background/opacity", "value": 100})).unwrap();
    s.execute("layer.setSwitch", json!({"layers": [t], "switch": "threeD", "value": true})).unwrap();
    // Bounds [x0, y0, x1, y1] of the red box and of the (white or light) letters in the frame.
    let bounds = |s: &Session| {
        let cid = s.active_comp_id().unwrap();
        let img = s.render(cid, s.time(), Default::default());
        let mut b: [Option<[i64; 4]>; 2] = [None, None];
        for y in 0..img.height as i64 {
            for x in 0..img.width as i64 {
                let px = img.get(x, y);
                let which = if px[3] > 0.5 && px[0] > 0.5 && px[1] < 0.3 {
                    0
                } else if px[3] > 0.5 && px[1] > 0.5 {
                    1
                } else {
                    continue;
                };
                b[which] = Some(b[which].map_or([x, y, x, y], |r| [r[0].min(x), r[1].min(y), r[2].max(x), r[3].max(y)]));
            }
        }
        (b[0].expect("a red box"), b[1].expect("letters"))
    };
    let (flat_box, flat_text) = bounds(&s);
    s.execute("prop.set", json!({"layer": t, "path": "transform/rotationY", "value": 60})).unwrap();
    let (turned_box, turned_text) = bounds(&s);
    let width = |b: [i64; 4]| b[2] - b[0];
    assert!(width(turned_box) * 10 < width(flat_box) * 8, "the box turns with the layer: {flat_box:?} → {turned_box:?}");
    assert!(width(turned_text) < width(flat_text), "{flat_text:?} → {turned_text:?}");
    for (b, tx) in [(flat_box, flat_text), (turned_box, turned_text)] {
        assert!(b[0] < tx[0] && b[1] < tx[1] && b[2] > tx[2] && b[3] > tx[3], "the box is around the letters: {tx:?} in {b:?}");
    }
}

/// `text.backgroundRects` gives the boxes where the picture has them: the covered area of a frame
/// that shows only the box (the letters' fill is off) sits inside the rectangle grown by 2
/// pixels, and the rectangle shrunk by 2 pixels sits inside the covered area.
#[test]
fn text_background_rects_query_matches_the_picture() {
    let (mut s, t) = session();
    // Off or missing: no rectangles.
    let r = s.execute("text.backgroundRects", json!({"layer": t})).unwrap();
    assert_eq!((r["rects"].as_array().map(Vec::len), r["drawn"].clone()), (Some(0), json!(false)), "{r}");
    // (Layer space is comp space moved by the position: anchor at 0, scale 100 %. The new text
    // is centred on its position, so the comp's middle keeps the whole box in the frame.)
    s.execute("prop.set", json!({"layer": t, "path": "transform/position", "value": [320, 160, 0]})).unwrap();
    s.execute("layer.setText", json!({"layer": t, "applyFill": false})).unwrap();
    s.execute("layer.setTextBackground", json!({"layer": t})).unwrap();
    s.execute("prop.set", json!({"layer": t, "path": "text/background/opacity", "value": 100})).unwrap();
    s.execute("prop.set", json!({"layer": t, "path": "text/background/radius", "value": 4})).unwrap();
    let r = s.execute("text.backgroundRects", json!({"layer": t})).unwrap();
    assert_eq!(r["drawn"], json!(true), "{r}");
    assert!(r["radius"].as_f64().is_some_and(|k| k > 3.9 && k < 4.1), "{r}");
    let rects = r["rects"].as_array().unwrap();
    assert_eq!(rects.len(), 1, "{r}");
    let q: Vec<f64> = rects[0].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect();
    let q = [q[0] + 320.0, q[1] + 160.0, q[2] + 320.0, q[3] + 160.0];
    assert!(q[0] > 2.0 && q[2] < 638.0 && q[1] > 2.0 && q[3] < 358.0, "the box is inside the frame: {q:?}");
    let cid = s.active_comp_id().unwrap();
    let img = s.render(cid, s.time(), Default::default());
    let mut b: Option<[f64; 4]> = None;
    for y in 0..img.height as i64 {
        for x in 0..img.width as i64 {
            if img.get(x, y)[3] > 0.5 {
                let (x, y) = (x as f64, y as f64);
                b = Some(b.map_or([x, y, x + 1.0, y + 1.0], |r| [r[0].min(x), r[1].min(y), r[2].max(x + 1.0), r[3].max(y + 1.0)]));
            }
        }
    }
    let b = b.expect("the box is drawn");
    assert!(b[0] >= q[0] - 2.0 && b[1] >= q[1] - 2.0 && b[2] <= q[2] + 2.0 && b[3] <= q[3] + 2.0, "the picture is inside the query: {b:?} in {q:?}");
    assert!(q[0] + 2.0 >= b[0] && q[1] + 2.0 >= b[1] && q[2] - 2.0 <= b[2] && q[3] - 2.0 <= b[3], "the query is inside the picture: {q:?} around {b:?}");
    // The query follows the time: two Source Text keys, two widths.
    s.execute("prop.addKey", json!({"layer": t, "path": "text/sourceText", "time": 1, "value": "Hi"})).unwrap();
    s.execute("prop.addKey", json!({"layer": t, "path": "text/sourceText", "time": 2, "value": "Hello there World"})).unwrap();
    let width = |s: &mut Session, time: f64| {
        let r = s.execute("text.backgroundRects", json!({"layer": t, "time": time})).unwrap();
        let q: Vec<f64> = r["rects"][0].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect();
        q[2] - q[0]
    };
    assert!(width(&mut s, 1.5) + 100.0 < width(&mut s, 2.5));
    // A layer that is not a text layer is refused.
    let solid = s.execute("layer.newSolid", json!({"name": "Solid", "width": 100, "height": 100})).unwrap()["layer"].as_u64().unwrap();
    let e = s.execute("text.backgroundRects", json!({"layer": solid})).unwrap_err().to_string();
    assert!(e.contains("not a text layer"), "{e}");
}

/// Extruded text in the Advanced 3D renderer is drawn from its outlines, not from the layer's
/// picture: the box is not drawn there, and the command and the query say so.
#[test]
fn text_background_reports_extruded_text() {
    let (mut s, t) = session();
    s.execute("layer.setTextBackground", json!({"layer": t})).unwrap();
    s.execute("comp.renderer", json!({"renderer": "advanced3d"})).unwrap();
    s.execute("layer.setSwitch", json!({"layers": [t], "switch": "threeD", "value": true})).unwrap();
    // Not extruded yet: drawn.
    let r = s.execute("text.backgroundRects", json!({"layer": t})).unwrap();
    assert!(r["drawn"] == json!(true) && r.get("notDrawn").is_none(), "{r}");
    s.execute("prop.set", json!({"layer": t, "path": "geometryOptions/extrusionDepth", "value": 40})).unwrap();
    let r = s.execute("text.backgroundRects", json!({"layer": t})).unwrap();
    assert_eq!(r["drawn"], json!(false), "{r}");
    assert!(r["notDrawn"].as_str().is_some_and(|w| w.contains("extruded")), "{r}");
    let r = s.execute("layer.setTextBackground", json!({"layer": t, "enabled": true})).unwrap();
    assert!(r["notDrawn"].as_str().is_some_and(|w| w.contains("extruded")), "{r}");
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

/// Removing a Background takes its selected rows and keys out of the selection, so that Delete
/// then acts on the layer instead of refusing over a row that no longer exists.
#[test]
fn text_background_remove_leaves_no_dead_selection() {
    let (mut s, t) = session();
    s.execute("layer.setTextBackground", json!({"layer": t})).unwrap();
    s.execute("prop.addKey", json!({"layer": t, "path": "text/background/opacity", "time": 0, "value": 20})).unwrap();
    let uid = text_group(&s).prop("background/opacity").unwrap().uid;
    s.execute("keys.select", json!({"keys": [{"layer": t, "prop": uid, "time": 0}]})).unwrap();
    s.state.selected_props = vec![(LayerId(t), uid)];
    s.execute("layer.setTextBackground", json!({"layer": t, "remove": true})).unwrap();
    assert!(s.state.selected_props.is_empty(), "{:?}", s.state.selected_props);
    assert!(s.state.selected_keys.is_empty());
}

/// With `selected`, one call changes every selected text layer that isn't locked and is one undo
/// step.
#[test]
fn text_background_selected_reaches_every_selected_text_layer() {
    let (mut s, a) = session();
    let b = s.execute("layer.newText", json!({"text": "Second"})).unwrap()["layer"].as_u64().unwrap();
    let locked = s.execute("layer.newText", json!({"text": "Locked"})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.select", json!({"layers": [a, b, locked]})).unwrap();
    s.execute("layer.setSwitch", json!({"layers": [locked], "switch": "lock", "value": true})).unwrap();
    let count = |s: &Session| s.active_comp().unwrap().layers.iter().filter(|l| l.props.group("text/background").is_some()).count();
    let steps = s.history.undo.len();
    s.execute("layer.setTextBackground", json!({"layer": a, "enabled": true, "selected": true})).unwrap();
    assert_eq!((count(&s), s.history.undo.len()), (2, steps + 1));
    s.execute("layer.setTextBackground", json!({"layer": a, "remove": true, "selected": true})).unwrap();
    assert_eq!((count(&s), s.history.undo.len()), (0, steps + 2));
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(count(&s), 2);
}

/// The layer the command names follows even when it is locked, as with `prop.set`: the reply
/// never claims a change that did not happen.
#[test]
fn text_background_selected_reaches_a_locked_named_layer() {
    let (mut s, a) = session();
    let b = s.execute("layer.newText", json!({"text": "Second"})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.select", json!({"layers": [a, b]})).unwrap();
    s.execute("layer.setSwitch", json!({"layers": [a], "switch": "lock", "value": true})).unwrap();
    let on = |s: &Session, id: u64| s.active_comp().unwrap().layer(LayerId(id)).unwrap().props.group("text/background").is_some();
    let r = s.execute("layer.setTextBackground", json!({"layer": a, "enabled": true, "selected": true})).unwrap();
    assert!(r["background"] == json!(true) && !r["group"].is_null(), "{r}");
    assert!(on(&s, a) && on(&s, b));
    s.execute("layer.setTextBackground", json!({"layer": a, "remove": true, "selected": true})).unwrap();
    assert!(!on(&s, a) && !on(&s, b));
}

/// An animation preset with an animator and Background values brings the box to a text layer
/// that never had one.
#[test]
fn animation_preset_with_background_values_adds_the_group() {
    let (mut s, t) = session();
    s.execute("layer.addTextAnimator", json!({"layer": t, "properties": ["tracking"]})).unwrap();
    s.execute("layer.setTextBackground", json!({"layer": t})).unwrap();
    s.execute("prop.set", json!({"layer": t, "path": "text/background/paddingX", "value": 33})).unwrap();
    let tg = text_group(&s);
    let padding = tg.prop("background/paddingX").unwrap().uid;
    let animator = tg.sub("animators").unwrap().groups().next().unwrap().uid;
    s.state.selected_props = vec![(LayerId(t), padding), (LayerId(t), animator)];
    let path = std::env::temp_dir().join(format!("ec-background-preset-{}.ecpreset", std::process::id()));
    let path = path.to_string_lossy().into_owned();
    s.execute("anim.savePreset", json!({"path": path})).unwrap();
    let other = s.execute("layer.newText", json!({"text": "Second"})).unwrap()["layer"].as_u64().unwrap();
    let r = s.execute("anim.applyPreset", json!({"path": path, "layers": [other]}));
    let _ = std::fs::remove_file(&path);
    let r = r.unwrap();
    assert_eq!(r["skipped"], json!([]), "{r}");
    let l = s.active_comp().unwrap().layer(LayerId(other)).unwrap();
    assert_eq!(l.props.prop("text/background/paddingX").unwrap().value, KV::Scalar(33.0));
}

/// Reveal Modified (UU) lists the Background values that differ from a new Background's.
#[test]
fn reveal_modified_lists_changed_background_values() {
    let (mut s, t) = session();
    s.execute("layer.setTextBackground", json!({"layer": t})).unwrap();
    s.execute("prop.set", json!({"layer": t, "path": "text/background/paddingX", "value": 33})).unwrap();
    let tg = text_group(&s);
    let (changed, same) = (tg.prop("background/paddingX").unwrap().uid, tg.prop("background/paddingY").unwrap().uid);
    let r = s.execute("anim.reveal", json!({"kind": "modified"})).unwrap();
    let shown: Vec<u64> = r["props"].as_array().unwrap().iter().filter_map(|p| p["prop"].as_u64()).collect();
    assert!(shown.contains(&changed) && !shown.contains(&same), "{shown:?}");
}
