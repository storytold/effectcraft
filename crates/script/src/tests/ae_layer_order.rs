//! `layer.property(n)` and the layer's `numProperties` use After Effects' top-level numbers
//! (`project::ae_order`): Marker is 1 and unused slots keep their place as empty groups, so a loop
//! over `numProperties` meets every slot and never a null.

use serde_json::json;

use super::{ok, session};

#[test]
fn layer_numbers_follow_after_effects() {
    let mut s = session();
    let o = ok(
        &mut s,
        r#"
        var c = app.project.items.addComp("M", 200, 200, 1, 2, 30);
        var solid = c.layers.addSolid([1, 1, 1], "S", 200, 200, 1);
        solid.Effects.addProperty("ADBE Slider Control");
        var shape = c.layers.addShape();
        var text = c.layers.addText("t");
        var cam = c.layers.addCamera("Cam", [100, 100]);
        function names(l) { var o = []; for (var i = 1; i <= l.numProperties; i++) o.push(l.property(i).matchName); return o; }
        [names(solid), names(shape), names(text), names(cam),
         solid.property(5)(1)(1).value, solid.property(5).propertyIndex, solid.property("Effects").propertyIndex,
         solid.property(1) === solid.marker || solid.property(1).matchName, solid.property(16)]
        "#,
    );
    let av = [
        "ADBE Marker",
        "ADBE Time Remapping",
        "ADBE MTrackers",
        "ADBE Mask Parade",
        "ADBE Effect Parade",
        "ADBE Transform Group",
        "ADBE Layer Styles",
        "ADBE Plane Options Group",
        "ADBE Extrsn Options Group",
        "ADBE Material Options Group",
        "ADBE Audio Group",
        "ADBE Data Group",
        "ADBE Layer Overrides",
        "ADBE Layer Sets",
        "ADBE Source Options Group",
    ];
    let vector = |first: &str| {
        json!([
            "ADBE Marker",
            first,
            "ADBE Mask Parade",
            "ADBE Effect Parade",
            "ADBE Transform Group",
            "ADBE Layer Styles",
            "ADBE Extrsn Options Group",
            "ADBE Material Options Group",
            "ADBE Audio Group",
            "ADBE Layer Sets"
        ])
    };
    let r = o.result.as_array().unwrap();
    assert_eq!(r[0], json!(av), "solid");
    assert_eq!(r[1], vector("ADBE Root Vectors Group"), "shape");
    assert_eq!(r[2], vector("ADBE Text Properties"), "text");
    assert_eq!(r[3], json!(["ADBE Marker", "ADBE Transform Group", "ADBE Camera Options Group"]), "camera");
    assert_eq!(r[4], json!(0), "the slider's value through property(5)");
    assert_eq!(r[5], json!(5));
    assert_eq!(r[6], json!(5), "propertyIndex by name is After Effects' too");
    assert_eq!(r[7], json!("ADBE Marker"));
    assert_eq!(r[8], json!(null), "past the last slot");
}

/// #3545: a slot has the same match name and number whether or not the layer uses it.
#[test]
fn a_used_slot_keeps_the_match_name_and_number_it_had_unused() {
    let mut s = session();
    let o = ok(
        &mut s,
        r#"
        var c = app.project.items.addComp("M", 200, 200, 1, 2, 30);
        c.layers.addText("t");
        function slot(n) { var p = c.layer(1).property(n); return [p.matchName, p.propertyIndex]; }
        slot("ADBE Extrsn Options Group")
        "#,
    );
    let unused = o.result;
    let l = s.active_comp().unwrap().layers.first().unwrap().id.0;
    s.execute("layer.setSwitch", json!({"layers": [l], "switch": "threeD", "value": true})).unwrap();
    s.execute("comp.settings", json!({"renderer": "advanced"})).unwrap();
    assert!(s.active_comp().unwrap().layers.first().unwrap().props.sub("geometryOptions").is_some(), "the layer uses the slot now");
    let o = ok(
        &mut s,
        r#"
        var p = app.project.activeItem.layer(1).property("ADBE Extrsn Options Group");
        [p.matchName, p.propertyIndex]
        "#,
    );
    assert_eq!(o.result, unused);
}

/// #3545: Time Remap is a property while it is off too, that reads as one and can't be set.
#[test]
fn an_unused_time_remap_is_a_property() {
    let mut s = session();
    let o = ok(
        &mut s,
        r#"
        var c = app.project.items.addComp("M", 200, 200, 1, 2, 30);
        var inner = app.project.items.addComp("I", 200, 200, 1, 2, 30);
        var l = c.layers.add(inner);
        function read(p) { return [p.propertyType === PropertyType.PROPERTY, p.propertyIndex, p.matchName, p.propertyValueType === PropertyValueType.OneD]; }
        function refusedWhileOff(f) { try { f(); return false; } catch (e) { return String(e).indexOf("while it is off") >= 0; } }
        var off = l.property(2), before = read(off), position = l.transform.position;
        var rest = [off.numKeys, off.value, off.isTimeVarying, off.canSetExpression, off.selected, off.parentProperty.name,
          refusedWhileOff(function () { off.setValue(1); }),
          refusedWhileOff(function () { off.setValueAtTime(0, 1); }),
          refusedWhileOff(function () { off.expression = "1"; }),
          refusedWhileOff(function () { off.selected = true; }),
          refusedWhileOff(function () { off.dimensionsSeparated = true; }),
          l.selectedProperties.length, position.dimensionsSeparated];
        l.timeRemapEnabled = true;
        [before, read(l.property("ADBE Time Remapping")), l.property(2).numKeys > 0, rest]
        "#,
    );
    let read = json!([true, 2, "ADBE Time Remapping", true]);
    assert_eq!(o.result, json!([read, read, true, [0, 0, false, false, false, "I", true, true, true, true, true, 0, false]]));
}

#[test]
fn walking_every_property_meets_no_null() {
    let mut s = session();
    let o = ok(
        &mut s,
        r#"
        var c = app.project.items.addComp("M", 200, 200, 1, 2, 30);
        var l = c.layers.addShape();
        var n = 0;
        function walk(g) {
          for (var i = 1; i <= g.numProperties; i++) {
            var p = g.property(i);
            if (p === null) throw new Error("null at " + i + " of " + g.name);
            if (p.propertyType === PropertyType.PROPERTY) n++; else walk(p);
          }
        }
        walk(l);
        n > 0
        "#,
    );
    assert_eq!(o.result, json!(true));
}

#[test]
fn an_unused_slot_is_the_same_by_number_and_match_name_and_callable() {
    let mut s = session();
    let o = ok(
        &mut s,
        r#"
        var c = app.project.items.addComp("M", 200, 200, 1, 2, 30);
        var l = c.layers.addSolid([1, 1, 1], "S", 200, 200, 1);
        var byName = l.property("ADBE Layer Styles"), byNumber = l.property(7);
        [byName !== null && byName.matchName, byName !== null && byName.numProperties, byNumber.propertyIndex, l.property(7)(1), l(12).name]
        "#,
    );
    assert_eq!(o.result, json!(["ADBE Layer Styles", 0, 7, null, "Data"]));
}
