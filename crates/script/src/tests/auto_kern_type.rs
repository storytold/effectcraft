//! `TextDocument.autoKernType` and the `AutoKernType` enum (After Effects' numbers: 11412 none,
//! 11413 metrics, 11414 optical), over the document's `kerning`.

use std::sync::Arc;

use effectcraft_engine::Session;
use effectcraft_keyframe::Kerning;
use serde_json::json;

use crate::{Outcome, run_code};

fn session() -> Session {
    let mut s = Session { expr: Some(Arc::new(effectcraft_expr::Expressions)), expr_check: Some(effectcraft_expr::check_syntax), ..Default::default() };
    crate::install(&mut s);
    s
}

fn ok(s: &mut Session, code: &str) -> Outcome {
    let o = run_code(s, code, "test.jsx");
    assert!(o.error.is_none(), "script failed: {:?}\noutput: {:?}", o.error, o.output);
    o
}

#[test]
fn auto_kern_type_reads_and_sets_the_kerning() {
    let mut s = session();
    let o = ok(
        &mut s,
        r#"
        var c = app.project.items.addComp("M", 200, 200, 1, 2, 30);
        var t = c.layers.addText("AVATAR");
        var p = t.property("Source Text"), out = [AutoKernType.NO_AUTO_KERN, AutoKernType.METRIC_KERN, AutoKernType.OPTICAL_KERN, p.value.autoKernType];
        var kinds = [AutoKernType.OPTICAL_KERN, AutoKernType.NO_AUTO_KERN, AutoKernType.METRIC_KERN];
        for (var i = 0; i < kinds.length; i++) { var d = p.value; d.autoKernType = kinds[i]; p.setValue(d); out.push(p.value.autoKernType); }
        var bad = [5, "11413", "toString", "__proto__", "constructor"];
        for (var i = 0; i < bad.length; i++) { var r = "accepted"; try { var d = p.value; d.autoKernType = bad[i]; } catch (e) { r = "refused"; } out.push(r); }
        out
        "#,
    );
    assert_eq!(o.result, json!([11412, 11413, 11414, 11413, 11414, 11412, 11413, "refused", "refused", "refused", "refused", "refused"]));
}

#[test]
fn no_auto_kern_keeps_a_manual_kerning_amount() {
    let mut s = session();
    s.execute("comp.new", json!({"name": "K", "width": 200, "height": 200, "duration": 1})).unwrap();
    let layer = s.execute("layer.newText", json!({"text": "AVATAR"})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.setText", json!({"layer": layer, "kerning": -40})).unwrap();
    let kerning = |s: &Session| effectcraft_engine::cmd::text_edit::layer_doc(s, effectcraft_project::LayerId(layer)).unwrap().style_at(0).kerning;
    assert_eq!(kerning(&s), Kerning::Manual(-40.0));
    // Setting NO_AUTO_KERN, or copying the value back, leaves the amount alone.
    let o = ok(
        &mut s,
        r#"
        var p = app.project.activeItem.layer(1).property("Source Text");
        var out = [p.value.autoKernType];
        var d = p.value; d.autoKernType = AutoKernType.NO_AUTO_KERN; p.setValue(d); out.push(p.value.autoKernType);
        d = p.value; d.autoKernType = d.autoKernType; p.setValue(d); out.push(p.value.autoKernType);
        out
        "#,
    );
    assert_eq!(o.result, json!([11412, 11412, 11412]));
    assert_eq!(kerning(&s), Kerning::Manual(-40.0));
    // From optical, NO_AUTO_KERN still switches to a manual amount of 0.
    let o = ok(
        &mut s,
        r#"
        var p = app.project.activeItem.layer(1).property("Source Text");
        var d = p.value; d.autoKernType = AutoKernType.OPTICAL_KERN; p.setValue(d);
        d = p.value; d.autoKernType = AutoKernType.NO_AUTO_KERN; p.setValue(d); p.value.autoKernType
        "#,
    );
    assert_eq!(o.result, json!(11412));
    assert_eq!(kerning(&s), Kerning::Manual(0.0));
}

#[test]
fn no_auto_kern_applies_to_every_character_of_the_written_document() {
    let mut s = session();
    s.execute("comp.new", json!({"name": "K", "width": 200, "height": 200, "duration": 1})).unwrap();
    let new_text = |s: &mut Session| s.execute("layer.newText", json!({"text": "AVA"})).unwrap()["layer"].as_u64().unwrap();
    // Bottom to top: script layers 3, 2 and 1.
    let later = new_text(&mut s);
    let first = new_text(&mut s);
    let plain = new_text(&mut s);
    let set = |s: &mut Session, layer: u64, range: [u64; 2], kerning: serde_json::Value| {
        s.execute("layer.setText", json!({"layer": layer, "range": range, "kerning": kerning})).unwrap();
    };
    set(&mut s, later, [1, 2], json!(-40));
    set(&mut s, first, [0, 1], json!(-40));
    set(&mut s, first, [2, 3], json!("optical"));
    ok(
        &mut s,
        r#"
        var comp = app.project.activeItem;
        var text = function (i) { return comp.layer(i).property("Source Text"); };
        // A snapshot with a manual first character, written to a metrics layer.
        var snapshot = text(2).value; snapshot.autoKernType = AutoKernType.NO_AUTO_KERN;
        text(1).setValue(snapshot);
        // Each layer's own value: metrics first, then manual first.
        for (var i = 2; i <= 3; i++) { var d = text(i).value; d.autoKernType = AutoKernType.NO_AUTO_KERN; text(i).setValue(d); }
        "#,
    );
    let kernings = |s: &Session, layer: u64| {
        let doc = effectcraft_engine::cmd::text_edit::layer_doc(s, effectcraft_project::LayerId(layer)).unwrap();
        [0, 1, 2].map(|i| doc.style_at(i).kerning)
    };
    let (zero, kept) = (Kerning::Manual(0.0), Kerning::Manual(-40.0));
    assert_eq!(kernings(&s, plain), [zero; 3]);
    assert_eq!(kernings(&s, first), [kept, zero, zero]);
    assert_eq!(kernings(&s, later), [zero, kept, zero]);
    // A mode set earlier on the same document covers every character, so none of the amounts stay.
    ok(
        &mut s,
        r#"
        var p = app.project.activeItem.layer(3).property("Source Text"), d = p.value;
        d.autoKernType = AutoKernType.OPTICAL_KERN;
        d.autoKernType = AutoKernType.NO_AUTO_KERN;
        d.autoKernType = AutoKernType.NO_AUTO_KERN;
        p.setValue(d);
        "#,
    );
    assert_eq!(kernings(&s, later), [zero; 3]);
}

#[test]
fn no_auto_kern_carries_to_key_times_and_new_layers() {
    let mut s = session();
    let o = ok(
        &mut s,
        r#"
        var c = app.project.items.addComp("M", 200, 200, 1, 2, 30);
        var p = c.layers.addText("AVA").property("Source Text");
        var d = p.value; d.autoKernType = AutoKernType.NO_AUTO_KERN; p.setValue(d);
        var manual = p.value; manual.autoKernType = AutoKernType.NO_AUTO_KERN;
        d = p.value; d.autoKernType = AutoKernType.METRIC_KERN; p.setValue(d);
        p.setValueAtTime(1, manual);
        var doc = new TextDocument("AVA"); doc.autoKernType = AutoKernType.NO_AUTO_KERN;
        var added = c.layers.addText(doc).property("Source Text");
        var boxed = c.layers.addBoxText([100, 100], doc).property("Source Text");
        [p.valueAtTime(1, false).autoKernType, added.value.autoKernType, boxed.value.autoKernType]
        "#,
    );
    assert_eq!(o.result, json!([11412, 11412, 11412]));
}
