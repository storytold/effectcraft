//! Objects a script keeps after `app.newProject()`, whose items get the same IDs again.

use serde_json::json;

use super::{ok, session};

#[test]
fn objects_of_a_closed_project_do_not_reach_the_new_one() {
    let mut s = session();
    let o = ok(
        &mut s,
        r#"
        function build(name) {
          var c = app.project.items.addComp(name, 100, 100, 1, 1, 25), l = c.layers.addSolid([1, 1, 1], name, 100, 100, 1);
          app.project.items.addFolder(name);
          app.project.renderQueue.items.add(c);
          return [c, l];
        }
        var old = build("Old"), comp = old[0], layer = old[1], root = app.project.rootFolder;
        var folder = app.project.item(2), queued = app.project.renderQueue.item(1), layers = comp.layers;
        var opacity = layer.opacity, marker = comp.markerProperty, source = layer.source, items = folder.items;
        app.newProject();
        var next = build("Next");
        var uses = [
          function () { comp.name = "Changed"; }, function () { layer.name = "Changed"; }, function () { folder.name = "Changed"; },
          function () { source.name = "Changed"; }, function () { opacity.setValue(5); }, function () { layers.addNull(); },
          function () { marker.setValueAtTime(0, new MarkerValue("Changed")); }, function () { queued.render = false; },
          function () { items.addFolder("Changed"); }, function () { items.addComp("Changed", 10, 10, 1, 1, 25); }, function () { return layer.containingComp; }, function () { comp.remove(); }
        ];
        var threw = uses.map(function (use) { try { use(); return "used"; } catch (e) { return e.message; } });
        var c = next[0], l = next[1], names = [];
        for (var i = 1; i <= app.project.numItems; i++) names.push(app.project.item(i).name);
        [
          threw.filter(function (m) { return m.indexOf("closed") < 0; }), names.indexOf("Changed"), l.name, l.opacity.value,
          c.numLayers, c.markerProperty.numKeys, app.project.renderQueue.item(1).render, root.numItems === app.project.rootFolder.numItems
        ]
        "#,
    );
    assert_eq!(o.result, json!([[], -1, "Next", 100, 1, 0, true, true]));
}
