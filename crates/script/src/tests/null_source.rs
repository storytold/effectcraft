//! A null layer's `source` (#1674): scripts written for After Effects name it with the null.

use effectcraft_engine::keyframe::Value as KV;
use serde_json::json;

use super::{comp_named, layer, ok, session};

/// The part of a Google Earth Studio export that makes a track point: a null with a text label.
#[test]
fn earth_studio_style_script_places_its_track_points() {
    let mut s = session();
    ok(
        &mut s,
        r#"
        var comp = app.project.items.addComp("Orbit", 1920, 1080, 1, 1, 10);
        var point = comp.layers.addNull();
        point.name = "Tower";
        point.source.name = "Tower";
        point.threeDLayer = true;
        point.position.setValue([-200, -250, 350]);
        point.orientation.setValue([-90, -45, 0]);
        point.xRotation.setValue(-1 * 30);
        var label = comp.layers.addText("Tower");
        label.name = "Tower label";
        label.threeDLayer = true;
        label.parent = point;
        label.position.setValue([0, 0, 0]);
        label.scale.setValue([5000, 5000, 5000]);
        "#,
    );
    let (_, c) = comp_named(&s, "Orbit");
    let (point, label) = (layer(c, "Tower"), layer(c, "Tower label"));
    assert_eq!(point.props.prop("transform/position").unwrap().value, KV::Vec3([-200.0, -250.0, 350.0]));
    assert_eq!(point.props.prop("transform/rotationX").unwrap().value, KV::Scalar(-30.0));
    assert_eq!(label.parent, Some(point.id));
    assert_eq!(label.props.prop("transform/scale").unwrap().value, KV::Vec3([5000.0, 5000.0, 5000.0]));
}

/// The source of a null keeps a name of its own: naming it leaves the layer's name alone, which
/// expressions use to find the layer.
#[test]
fn naming_a_nulls_source_keeps_the_layers_name() {
    let mut s = session();
    let o = ok(
        &mut s,
        r#"
        var n = app.project.items.addComp("C", 100, 100, 1, 1, 24).layers.addNull();
        n.name = "Control";
        n.source.name = "Control solid";
        [n.name, n.source.name]
        "#,
    );
    assert_eq!(o.result, json!(["Control", "Control solid"]));
}

/// Scripts look for the layers made from an item by comparing the ids of their sources.
#[test]
fn a_nulls_source_has_no_project_items_id() {
    let mut s = session();
    let o = ok(
        &mut s,
        r#"
        var c = app.project.items.addComp("C", 100, 100, 1, 1, 24);
        c.layers.addSolid([1, 0, 0], "Red", 100, 100, 1);
        c.layers.addNull();
        c.layers.addNull();
        var found = [], ids = {};
        for (var i = 1; i <= c.numLayers; i++) {
          ids[c.layer(i).source.id] = true;
          for (var j = 1; j <= app.project.numItems; j++) {
            if (c.layer(i).source.id === app.project.item(j).id) found.push(app.project.item(j).name);
          }
        }
        [found, Object.keys(ids).length]
        "#,
    );
    assert_eq!(o.result, json!([["Red"], 3]));
}

/// A null has no item in the Project panel. Commands that are given no item take the one selected
/// there, so a call on the null's source must stop before it reaches them.
#[test]
fn a_nulls_source_never_stands_for_the_selected_item() {
    let mut s = session();
    let o = ok(
        &mut s,
        r#"
        var comp = app.project.items.addComp("C", 100, 100, 1, 1, 24);
        var point = comp.layers.addNull();
        var clip = app.project.importPlaceholder("Clip", 100, 100, 24, 1);
        clip.selected = true;
        var calls = [
          function () { point.source.replaceWithSolid([1, 0, 0], "Red", 50, 50); },
          function () { point.source.remove(); },
          function () { comp.layers.add(point.source); },
        ];
        var said = calls.map(function (call) { try { call(); return "no error"; } catch (e) { return e.message; } });
        [said, clip.width, app.project.numItems, comp.numLayers]
        "#,
    );
    let refused = "a null layer's source is not an item of the Project panel";
    assert_eq!(o.result, json!([[refused, refused, refused], 100, 2, 1]));
}
