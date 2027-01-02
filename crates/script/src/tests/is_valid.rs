//! `isValid(obj)`: whether what a script holds is still in the project.

use serde_json::json;

use super::{ok, session};

#[test]
fn is_valid_tells_what_was_deleted() {
    let mut s = session();
    let o = ok(
        &mut s,
        r#"
        var c = app.project.items.addComp("C", 200, 200, 1, 2, 30);
        var layer = c.layers.addSolid([1, 1, 1], "S", 200, 200, 1);
        var effect = layer.Effects.addProperty("ADBE Slider Control"), slider = effect(1);
        var transform = layer.transform, mask = layer.Masks.addProperty("ADBE Mask Atom");
        var styles = layer.property("ADBE Layer Styles"), marker = layer.marker, compMarker = c.markerProperty;
        var folder = app.project.items.addFolder("F");
        var queued = app.project.renderQueue.items.add(c), module = queued.outputModule(1);
        function all() { return [c, layer, layer.source, effect, slider, mask, folder, queued, module].map(isValid).join(" "); }
        var out = [all()];
        out.push([transform, styles, marker, compMarker].map(isValid).join(" "));
        effect.remove();
        mask.remove();
        folder.remove();
        queued.remove();
        out.push(all());
        layer.remove();
        out.push([layer, transform, styles, marker, c, compMarker].map(isValid).join(" "));
        c.remove();
        out.push([c, compMarker].map(isValid).join(" "));
        out.concat([isValid(app), isValid(app.project), isValid(app.project.rootFolder), isValid(new Shape()), isValid(null), isValid(undefined)])
        "#,
    );
    assert_eq!(
        o.result,
        json!([
            "true true true true true true true true true",
            "true true true true",
            "true true true false false false false false false",
            "false false false false true true",
            "false false",
            true,
            true,
            true,
            true,
            false,
            false
        ])
    );
}

#[test]
fn a_script_can_have_its_own_is_valid() {
    assert_eq!(ok(&mut session(), "const isValid = 1; isValid").result, json!(1));
}

#[test]
fn an_output_module_that_was_undone_is_not_valid() {
    let o = ok(
        &mut session(),
        r#"
        var queued = app.project.renderQueue.items.add(app.project.items.addComp("C", 100, 100, 1, 1, 25));
        queued.outputModuleAdd();
        var first = queued.outputModule(1), second = queued.outputModule(2), before = [first, second].map(isValid);
        app.executeCommand(16);
        [before, [first, second].map(isValid)]
        "#,
    );
    assert_eq!(o.result, json!([[true, true], [true, false]]));
}
