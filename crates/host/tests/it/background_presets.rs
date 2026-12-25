//! The Backgrounds animation presets through the wired session (with the expression engine):
//! each one renders a non-flat, finite, deterministic frame that keeps moving, and undoes.

use effectcraft_engine::render::RenderOpts;
use effectcraft_time::Tick;
use serde_json::json;

type Frame = Vec<[f32; 4]>;

/// The frame at `secs`, its mean luma, luma standard deviation and whether any channel is not finite.
fn frame(s: &effectcraft_engine::Session, secs: f64) -> (Frame, f64, f64, bool) {
    let Some(cid) = s.active_comp_id() else { panic!("no active comp") };
    let img = s.render(cid, Tick::from_seconds_f64(secs), RenderOpts { scale: 1.0, ..Default::default() });
    let bad = img.data.iter().any(|p| p.iter().any(|c| !c.is_finite()));
    let l: Vec<f64> = img.data.iter().map(|p| 0.2126 * p[0] as f64 + 0.7152 * p[1] as f64 + 0.0722 * p[2] as f64).collect();
    let n = l.len().max(1) as f64;
    let mean = l.iter().sum::<f64>() / n;
    let sd = (l.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / n).sqrt();
    (img.data.clone(), mean, sd, bad)
}

fn diff(a: &[[f32; 4]], b: &[[f32; 4]]) -> f64 {
    a.iter().zip(b).map(|(p, q)| (0..3).map(|i| (p[i] - q[i]).abs() as f64).sum::<f64>()).sum()
}

#[test]
fn every_background_preset_renders_moves_and_undoes() {
    let mut s = effectcraft_host::session();
    s.execute("comp.new", json!({"name": "BG", "width": 640, "height": 360, "frameRate": 30, "duration": 8})).unwrap();
    let solid = s.execute("layer.newSolid", json!({"name": "S", "color": "#ffffff"})).unwrap()["layer"].as_u64().unwrap();
    let list = s.execute("anim.builtinPresets", json!({"category": "Backgrounds"})).unwrap();
    let list = list.as_array().unwrap().clone();
    assert!(list.len() >= 15, "{}", list.len());
    for p in &list {
        let id = p["id"].as_str().unwrap();
        s.execute("time.set", json!({"time": 0.0})).unwrap();
        let r = s.execute("anim.applyBuiltinPreset", json!({"layers": [solid], "preset": id})).unwrap();
        assert_eq!(r["skipped"], json!([]), "{id}");
        let mut frames = Vec::new();
        for t in [0.0, 1.3, 3.7] {
            let (px, mean, sd, nan) = frame(&s, t);
            if let Some(dir) = std::env::var_os("EC_PRESET_DUMP") {
                // Contact-sheet helper for reviewing the looks by eye (not part of the check).
                let mut ppm = b"P6\n640 360\n255\n".to_vec();
                ppm.extend(px.iter().flat_map(|p| (0..3).map(|i| (p[i].clamp(0.0, 1.0) * 255.0) as u8)));
                let _ = std::fs::write(std::path::Path::new(&dir).join(format!("{id}_{t}.ppm")), ppm);
            }
            assert!(!nan, "{id} @ {t}: NaN or infinite pixel");
            assert!(sd > 0.015, "{id} @ {t}: flat frame (mean {mean:.3}, sd {sd:.4})");
            if frames.is_empty() {
                let (again, ..) = frame(&s, t);
                assert!(px == again, "{id} @ {t}: render is not deterministic");
            }
            frames.push(px);
        }
        assert!(diff(&frames[0], &frames[1]) > 100.0, "{id}: frame does not move between 0 s and 1.3 s");
        assert!(diff(&frames[1], &frames[2]) > 100.0, "{id}: frame does not move between 1.3 s and 3.7 s");
        s.execute("edit.undo", json!({})).unwrap();
        let fx = s.active_comp().map_or(1, |c| c.layers[0].effects().map_or(0, |fx| fx.groups().count()));
        assert_eq!(fx, 0, "{id}: undo removes the effects");
    }
}

/// #1510: each Behaviors preset keeps its layer moving (position, scale, rotation or opacity
/// changes over time) and renders finite, deterministic frames.
#[test]
fn every_behavior_preset_renders_and_moves() {
    let mut s = effectcraft_host::session();
    s.execute("comp.new", json!({"name": "BH", "width": 160, "height": 90, "frameRate": 30, "duration": 8})).unwrap();
    // A small white square in the middle so position, scale and rotation changes are visible.
    let solid = s.execute("layer.newSolid", json!({"name": "S", "color": "#ffffff", "width": 60, "height": 60})).unwrap()["layer"].as_u64().unwrap();
    let list = s.execute("anim.builtinPresets", json!({"category": "Behaviors"})).unwrap();
    let list = list.as_array().unwrap().clone();
    assert!(list.len() >= 20, "{}", list.len());
    for p in &list {
        let id = p["id"].as_str().unwrap();
        s.execute("time.set", json!({"time": 0.0})).unwrap();
        let r = s.execute("anim.applyBuiltinPreset", json!({"layers": [solid], "preset": id})).unwrap();
        assert_eq!(r["skipped"], json!([]), "{id}");
        let mut frames = Vec::new();
        // Times chosen off the periods of every preset so no two samples coincide.
        for t in [0.03, 0.13, 0.41, 0.97, 1.73] {
            let (px, _, _, nan) = frame(&s, t);
            assert!(!nan, "{id} @ {t}: NaN or infinite pixel");
            let (again, ..) = frame(&s, t);
            assert!(px == again, "{id} @ {t}: render is not deterministic");
            frames.push(px);
        }
        let moved = (1..frames.len()).any(|i| diff(&frames[0], &frames[i]) > 20.0);
        assert!(moved, "{id}: the layer does not move ({:?})", (1..frames.len()).map(|i| diff(&frames[0], &frames[i])).collect::<Vec<_>>());
        s.execute("edit.undo", json!({})).unwrap();
    }
}

#[test]
fn typewriter_cursor_preset_types_and_blinks_with_expressions() {
    let mut s = effectcraft_host::session();
    s.execute("comp.new", json!({"name": "TC", "width": 640, "height": 360, "frameRate": 30, "duration": 4})).unwrap();
    let layer = s.execute("layer.newText", json!({"text": "Hello World", "size": 60})).unwrap()["layer"].as_u64().unwrap();
    // Give the two halves distinct fill colors so the test proves per-character colors survive.
    s.execute("layer.setText", json!({"layer": layer, "range": [0, 5], "fill": "#ff0000"})).unwrap();
    s.execute("layer.setText", json!({"layer": layer, "range": [5, 11], "fill": "#0000ff"})).unwrap();
    s.execute("time.set", json!({"time": 0.0})).unwrap();
    s.execute("layer.applyTextPreset", json!({"layer": layer, "preset": "typewriterCursor"})).unwrap();
    s.execute("layer.applyTextPreset", json!({"layer": layer, "preset": "typewriterCursor"})).unwrap();
    assert_eq!(s.active_comp().unwrap().layers[0].props.group("text/animators").unwrap().groups().count(), 4);
    s.execute("prop.set", json!({"layer": layer, "path": "text/animators/#4/properties/fillColor", "value": [0, 1, 0, 1]})).unwrap();

    let cov = |px: &Frame| px.iter().filter(|p| p[3] > 0.5).count();
    let has_red = |px: &Frame| px.iter().any(|p| p[3] > 0.5 && p[0] > 0.7 && p[2] < 0.2);
    let has_blue = |px: &Frame| px.iter().any(|p| p[3] > 0.5 && p[2] > 0.7 && p[0] < 0.2);
    let has_green = |px: &Frame| px.iter().any(|p| p[3] > 0.5 && p[1] > 0.7 && p[0] < 0.2 && p[2] < 0.2);

    let f_start = frame(&s, 0.0).0;
    let f_typing_off_phase = frame(&s, 0.6).0;
    let f_typing_mid = frame(&s, 1.6).0;
    let f_done_on = frame(&s, 2.1).0;
    let f_done_off = frame(&s, 2.6).0;

    assert!(cov(&f_start) > 0, "cursor is visible at t=0");
    // While typing (even at t=0.6 during the blink off-phase), the cursor must remain solid:
    // on a short 2-char string over 2s, both t=0.1 and t=0.6 have n=0 and must show "|".
    assert!(cov(&f_typing_off_phase) > cov(&f_start), "typing progresses over time: {} -> {}", cov(&f_start), cov(&f_typing_off_phase));
    assert!(has_red(&f_typing_mid) && has_blue(&f_typing_mid), "multi-color runs are preserved while typing");
    assert!(has_red(&f_done_off) && has_blue(&f_done_off), "multi-color runs are preserved after typing finishes");
    assert!(cov(&f_done_off) > cov(&f_typing_mid), "all characters are visible after typing finishes");
    assert!(cov(&f_done_on) > cov(&f_done_off), "blinking cursor adds pixels when on after typing finishes");
    assert!(has_green(&f_done_on), "cursor uses its selected color instead of the last character's color");
    assert!(has_red(&f_done_on) && has_blue(&f_done_on), "cursor color leaves the text's color runs unchanged");

    s.execute("edit.undo", json!({})).unwrap();
    s.execute("edit.undo", json!({})).unwrap();
    s.execute("edit.undo", json!({})).unwrap();
    s.execute("edit.undo", json!({})).unwrap();
    let l = &s.active_comp().unwrap().layers[0];
    assert!(!l.props.prop("text/sourceText").unwrap().has_expression());
    assert_eq!(l.props.group("text/animators").unwrap().groups().count(), 0);

    // Verify cursor never blinks out before all characters are shown.
    let mut s2 = effectcraft_host::session();
    s2.execute("comp.new", json!({"name": "TC2", "width": 640, "height": 360, "frameRate": 30, "duration": 4})).unwrap();
    let short = s2.execute("layer.newText", json!({"text": "AB", "size": 60})).unwrap()["layer"].as_u64().unwrap();
    s2.execute("time.set", json!({"time": 0.0})).unwrap();
    s2.execute("layer.applyTextPreset", json!({"layer": short, "preset": "typewriterCursor"})).unwrap();
    let f_short_on_phase = frame(&s2, 0.1).0;
    let f_short_off_phase = frame(&s2, 0.6).0;
    assert!(cov(&f_short_off_phase) > 0 && f_short_on_phase == f_short_off_phase, "cursor stays solid while characters remain");
}

#[test]
fn typewriter_cursor_composes_and_animates_existing_source_text_expression() {
    let mut s = effectcraft_host::session();
    s.execute("comp.new", json!({"name": "TC expression", "width": 640, "height": 360, "frameRate": 30, "duration": 4})).unwrap();
    let layer = s.execute("layer.newText", json!({"text": "Score", "size": 60})).unwrap()["layer"].as_u64().unwrap();
    s.execute("prop.setExpression", json!({"layer": layer, "path": "text/sourceText", "expression": "value + \"!\""})).unwrap();

    s.execute("layer.applyTextPreset", json!({"layer": layer, "preset": "typewriterCursor"})).unwrap();
    let layer_doc = &s.active_comp().unwrap().layers[0];
    let composed = &layer_doc.props.prop("text/sourceText").unwrap().expr.as_ref().unwrap().text;
    assert!(composed.contains("eval(\"__add(value,"), "{composed}");
    assert!(composed.contains("source=76616c7565202b20222122"), "{composed}");
    let initial_animator_count = s.active_comp().unwrap().layers[0].props.group("text/animators").unwrap().groups().count();
    assert_eq!(initial_animator_count, 2);

    let mid = s.execute("prop.get", json!({"layer": layer, "path": "text/sourceText", "time": 1.0})).unwrap();
    let done = s.execute("prop.get", json!({"layer": layer, "path": "text/sourceText", "time": 2.6})).unwrap();
    assert_eq!(mid["evaluated"], "Sco|", "{mid}");
    assert_eq!(done["evaluated"], "Score!", "{done}");

    s.execute("time.set", json!({"time": 1.0})).unwrap();
    let second = s.execute("layer.applyTextPreset", json!({"layer": layer, "preset": "typewriterCursor"})).unwrap();
    assert_eq!(second["animators"].as_array().unwrap().len(), 2);
    let layer_doc = &s.active_comp().unwrap().layers[0];
    let second_start = layer_doc.props.group("text/animators/#3").unwrap().prop("selectors/rangeSelector/start").unwrap();
    assert!((second_start.keys.first().unwrap().time.seconds() - 1.0).abs() < 0.01);
    assert!((second_start.keys.last().unwrap().time.seconds() - 3.0).abs() < 0.01);
    let second_application_animator_count = layer_doc.props.group("text/animators").unwrap().groups().count();
    assert_eq!(second_application_animator_count, initial_animator_count + 2, "each application adds its own two animators");
    let done_after_second = s.execute("prop.get", json!({"layer": layer, "path": "text/sourceText", "time": 3.6})).unwrap();
    assert_eq!(done_after_second["evaluated"], "Score!", "{done_after_second}");
}

#[test]
fn typewriter_cursor_applied_again_types_the_text_again_from_the_later_time() {
    let mut s = effectcraft_host::session();
    s.execute("comp.new", json!({"name": "TC retype", "width": 640, "height": 360, "frameRate": 30, "duration": 6})).unwrap();
    let layer = s.execute("layer.newText", json!({"text": "Score", "size": 60})).unwrap()["layer"].as_u64().unwrap();
    s.execute("time.set", json!({"time": 0.0})).unwrap();
    s.execute("layer.applyTextPreset", json!({"layer": layer, "preset": "typewriterCursor"})).unwrap();
    s.execute("time.set", json!({"time": 3.0})).unwrap();
    s.execute("layer.applyTextPreset", json!({"layer": layer, "preset": "typewriterCursor"})).unwrap();
    let mut text_at = |secs: f64| s.execute("prop.get", json!({"layer": layer, "path": "text/sourceText", "time": secs})).unwrap()["evaluated"].clone();

    // The first ramp runs 0 s to 2 s and the second 3 s to 5 s, each from 0 % to 100 %: half of
    // the five characters (rounded down) are typed halfway through a ramp.
    assert_eq!(text_at(1.0), "Sc|");
    assert_eq!(text_at(2.6), "Score");
    assert_eq!(text_at(4.0), "Sc|", "the second application types the text again");
    assert_eq!(text_at(5.6), "Score");
}

#[test]
fn typewriter_cursor_applied_again_keeps_the_cursor_colour_in_every_ramp() {
    let mut s = effectcraft_host::session();
    s.execute("comp.new", json!({"name": "TC colour", "width": 640, "height": 360, "frameRate": 30, "duration": 6})).unwrap();
    let layer = s.execute("layer.newText", json!({"text": "Score", "size": 60})).unwrap()["layer"].as_u64().unwrap();
    s.execute("time.set", json!({"time": 0.0})).unwrap();
    s.execute("layer.applyTextPreset", json!({"layer": layer, "preset": "typewriterCursor"})).unwrap();
    s.execute("prop.set", json!({"layer": layer, "path": "text/animators/#2/properties/fillColor", "value": [0, 1, 0, 1]})).unwrap();
    s.execute("time.set", json!({"time": 3.0})).unwrap();
    s.execute("layer.applyTextPreset", json!({"layer": layer, "preset": "typewriterCursor"})).unwrap();

    let has_green = |img: &Frame| img.iter().any(|p| p[3] > 0.5 && p[1] > 0.7 && p[0] < 0.2 && p[2] < 0.2);
    assert!(has_green(&frame(&s, 1.0).0), "the cursor is green during the first ramp");
    assert!(has_green(&frame(&s, 4.0).0), "the cursor is green during the second ramp");
}

#[test]
fn typewriter_cursor_rewrites_arithmetic_inside_the_preserved_expression() {
    let mut s = effectcraft_host::session();
    s.execute("comp.new", json!({"name": "TC rewrite", "width": 640, "height": 360, "frameRate": 30, "duration": 4})).unwrap();
    let layer = s.execute("layer.newText", json!({"text": "unused", "size": 60})).unwrap()["layer"].as_u64().unwrap();
    s.execute("prop.setExpression", json!({"layer": layer, "path": "text/sourceText", "expression": "String([1, 2] * 2)"})).unwrap();
    s.execute("layer.applyTextPreset", json!({"layer": layer, "preset": "typewriterCursor"})).unwrap();

    let result = s.execute("prop.get", json!({"layer": layer, "path": "text/sourceText", "time": 2.6})).unwrap();
    assert_eq!(result["evaluated"], "2,4", "{result}");
}

#[test]
fn typewriter_cursor_preserves_text_style_expressions_and_rejects_rebound_animators() {
    let mut s = effectcraft_host::session();
    s.execute("comp.new", json!({"name": "TC style", "width": 640, "height": 360, "frameRate": 30, "duration": 4})).unwrap();
    let layer = s.execute("layer.newText", json!({"text": "Score", "size": 60})).unwrap()["layer"].as_u64().unwrap();
    s.execute("prop.setExpression", json!({"layer": layer, "path": "text/sourceText", "expression": "text.sourceText.style.setFillColor([1, 0, 0, 1], 0, 5)"}))
        .unwrap();
    s.execute("layer.applyTextPreset", json!({"layer": layer, "preset": "typewriterCursor"})).unwrap();

    let image = frame(&s, 2.6).0;
    assert!(image.iter().any(|pixel| pixel[3] > 0.5 && pixel[0] > 0.7 && pixel[1] < 0.2 && pixel[2] < 0.2), "source TextStyle operation is retained");

    let cursor_uid = s.active_comp().unwrap().layers[0].props.group("text/animators/#1").unwrap().uid;
    s.execute("prop.renameGroup", json!({"layer": layer, "prop": cursor_uid, "name": "Renamed Cursor"})).unwrap();
    let animator_count = s.active_comp().unwrap().layers[0].props.group("text/animators").unwrap().groups().count();
    let error = s.execute("layer.applyTextPreset", json!({"layer": layer, "preset": "typewriterCursor"})).unwrap_err();
    assert!(error.to_string().contains("cursor animator binding"), "{error}");
    assert_eq!(s.active_comp().unwrap().layers[0].props.group("text/animators").unwrap().groups().count(), animator_count);
}

#[test]
fn typewriter_cursor_color_fills_cursor_on_stroke_only_text() {
    let mut s = effectcraft_host::session();
    s.execute("comp.new", json!({"name": "TC stroke", "width": 640, "height": 360, "frameRate": 30, "duration": 4})).unwrap();
    let layer = s
        .execute("layer.newText", json!({"text": " ", "size": 60, "applyFill": false, "applyStroke": true, "stroke": "#ff0000", "strokeWidth": 2}))
        .unwrap()["layer"]
        .as_u64()
        .unwrap();
    s.execute("layer.applyTextPreset", json!({"layer": layer, "preset": "typewriterCursor"})).unwrap();
    s.execute("prop.set", json!({"layer": layer, "path": "text/animators/#2/properties/fillColor", "value": [0, 1, 0, 1]})).unwrap();
    s.execute("prop.set", json!({"layer": layer, "path": "text/animators/#2/properties/strokeColor", "value": [0, 0, 1, 1]})).unwrap();

    let has_green = |img: &Frame| img.iter().any(|p| p[3] > 0.5 && p[1] > 0.7 && p[0] < 0.2 && p[2] < 0.2);
    let has_blue = |img: &Frame| img.iter().any(|p| p[3] > 0.5 && p[2] > 0.7 && p[0] < 0.2 && p[1] < 0.2);
    let has_red = |img: &Frame| img.iter().any(|p| p[3] > 0.5 && p[0] > 0.7 && p[1] < 0.2 && p[2] < 0.2);
    for (mode, fill, stroke) in [(0, true, false), (1, false, true), (2, true, true)] {
        s.execute("prop.set", json!({"layer": layer, "path": "text/animators/#2/properties/cursorPaint", "value": mode})).unwrap();
        let image = frame(&s, 0.0).0;
        assert_eq!(has_green(&image), fill, "fill mode {mode}");
        assert_eq!(has_blue(&image), stroke, "stroke mode {mode}");
        assert!(!has_red(&image), "cursor does not inherit the source text's stroke in mode {mode}");
    }
    s.execute("prop.set", json!({"layer": layer, "path": "text/animators/#2/properties/cursorPaint", "value": 1})).unwrap();
    s.execute("prop.set", json!({"layer": layer, "path": "text/animators/#2/properties/cursorStrokeWidth", "value": 8})).unwrap();
    let cursor = frame(&s, 0.0).0;
    s.execute("layer.setText", json!({"layer": layer, "strokeWidth": 24})).unwrap();
    let after_source_stroke_change = frame(&s, 0.0).0;
    assert_eq!(cursor, after_source_stroke_change, "the cursor stroke width is independent of the source text width");
    assert!(has_blue(&after_source_stroke_change), "cursor remains visible with its own stroke width");
}
