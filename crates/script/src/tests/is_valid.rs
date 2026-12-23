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
        var folder = app.project.items.addFolder("F");
        var queued = app.project.renderQueue.items.add(c), module = queued.outputModule(1);
        function all() { return [c, layer, layer.source, effect, slider, mask, folder, queued, module].map(isValid).join(" "); }
        var out = [all()];
        effect.remove();
        mask.remove();
        folder.remove();
        queued.remove();
        out.push(all());
        layer.remove();
        out.push(isValid(layer), isValid(transform), isValid(c));
        c.remove();
        out.push(isValid(c));
        out.concat([isValid(app), isValid(app.project), isValid(app.project.rootFolder), isValid(new Shape()), isValid(null), isValid(undefined)])
        "#,
    );
    assert_eq!(
        o.result,
        json!([
            "true true true true true true true true true",
            "true true true false false false false false false",
            false,
            false,
            true,
            false,
            true,
            true,
            true,
            true,
            false,
            false
        ])
    );
}
