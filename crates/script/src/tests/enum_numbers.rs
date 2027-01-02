//! The numbers behind the enum names, which some scripts write out: After Effects', as listed in
//! docsforadobe/Types-for-Adobe.

use serde_json::json;

use super::{comp_named, ok, session};

#[test]
fn enum_names_have_after_effects_numbers() {
    let o = ok(
        &mut session(),
        r#"
        function numbers(e, names) { return names.map(function (n) { return e[n]; }); }
        [numbers(BlendingMode, ["NORMAL", "LINEAR_BURN", "COLOR_BURN", "ADD", "SCREEN", "OVERLAY", "DIFFERENCE", "LUMINOSITY",
           "SILHOUETE_ALPHA", "SILHOUETTE_ALPHA", "LUMINESCENT_PREMUL", "LIGHTER_COLOR", "DARKER_COLOR", "SUBTRACT", "DIVIDE"]),
         numbers(LayerQuality, ["WIREFRAME", "DRAFT", "BEST"]),
         numbers(PropertyType, ["PROPERTY", "NAMED_GROUP", "INDEXED_GROUP"]),
         numbers(TimeDisplayType, ["TIMECODE", "FRAMES"])]
        "#,
    );
    assert_eq!(
        o.result,
        json!([
            [5212, 5217, 5218, 5220, 5222, 5226, 5233, 5239, 5242, 5242, 5245, 5246, 5247, 5248, 5249],
            [4612, 4613, 4614],
            [6212, 6213, 6214],
            [2012, 2013]
        ])
    );
}

#[test]
fn a_blending_mode_number_sets_the_mode_of_that_name() {
    let mut s = session();
    let names = ok(
        &mut s,
        r#"
        var c = app.project.items.addComp("C", 100, 100, 1, 1, 25), names = [];
        for (var n = 5212; n <= 5249; n++) {
          var layer = c.layers.addSolid([1, 1, 1], "S", 100, 100, 1);
          layer.blendingMode = n;
          names.unshift(Object.keys(BlendingMode).filter(function (k) { return BlendingMode[k] === layer.blendingMode; })[0]);
        }
        names"#,
    )
    .result;
    let set: Vec<String> = comp_named(&s, "C")
        .1
        .layers
        .iter()
        .map(|l| l.blend_mode.label().to_uppercase().replace(' ', "_").replace("SILHOUETTE_ALPHA", "SILHOUETE_ALPHA"))
        .collect();
    assert_eq!(names, json!(set));
    assert_eq!(set.len(), 38);
    assert_eq!(set[38 - 1 - 8], "ADD");
}
