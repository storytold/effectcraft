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

#[test]
fn every_way_to_replace_the_project_retires_its_objects() {
    for replace in ["app.newProject()", "app.project.close(CloseOptions.DO_NOT_SAVE_CHANGES)", "app.executeCommand('file.closeProject')"] {
        let o = ok(
            &mut session(),
            &format!(
                r#"
                var old = app.project.items.addComp("Old", 100, 100, 1, 1, 25);
                {replace};
                var next = app.project.items.addComp("Next", 100, 100, 1, 1, 25), message = "";
                try {{ old.name = "Changed"; }} catch (e) {{ message = e.message; }}
                [message, next.name, app.project.item(1) === next]
                "#
            ),
        );
        assert_eq!(o.result, json!(["the object belongs to a project that is closed", "Next", true]), "{replace}");
    }
}

#[test]
fn a_panel_keeps_no_object_of_a_project_closed_from_the_menu() {
    let mut s = session();
    ok(
        &mut s,
        r#"
        var old = app.project.items.addComp("Old", 100, 100, 1, 1, 25), w = new Window("palette", "P");
        w.add("button", undefined, "Rename", { name: "rename" }).onClick = function () {
          try { old.name = "Changed"; } catch (e) { writeLn(e.message); }
        };
        w.show();
        "#,
    );
    s.execute("file.newProject", json!({})).unwrap();
    s.execute("comp.new", json!({"name": "Next"})).unwrap();
    let r = s.execute("scriptui.click", json!({"widget": "rename"})).unwrap();
    assert_eq!(r["output"], "the object belongs to a project that is closed");
    assert!(s.project.items.values().any(|i| i.name == "Next"));
}

#[test]
fn an_argument_that_replaces_the_project_changes_nothing_in_the_new_one() {
    for change in [
        "old.name = trap",
        "old.comment = trap",
        "old.label = trap",
        "old.time = trap",
        "old.workAreaStart = trap",
        "old.layers.addSolid([1, 1, 1], trap, 10, 10, 1)",
        "old.layers.addCamera(trap, [0, 0])",
        "old.layers.addLight(trap, [0, 0])",
    ] {
        let o = ok(
            &mut session(),
            &format!(
                r#"
                var old = app.project.items.addComp("Old", 100, 100, 1, 2, 25), next, message = "";
                function replace() {{ app.newProject(); next = app.project.items.addComp("Next", 100, 100, 1, 2, 25); return "1"; }}
                var trap = {{ toString: replace, valueOf: replace }};
                function state() {{ return [next.name, next.comment, next.label, next.time, next.workAreaStart, next.numLayers].join(); }}
                replace(); var fresh = state();
                old = next;
                try {{ {change}; }} catch (e) {{ message = e.message; }}
                [message, state() === fresh]
                "#
            ),
        );
        assert_eq!(o.result, json!(["the object belongs to a project that is closed", true]), "{change}");
    }
}
