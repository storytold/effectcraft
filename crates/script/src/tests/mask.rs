//! The attributes of a mask: colour, motion blur, feather falloff and RotoBezier.

use serde_json::json;

use super::{ok, session};
use crate::run_code;

const MASKS: &str = "var layer = app.project.items.addComp('C', 100, 100, 1, 1, 25).layers.addSolid([1, 1, 1], 'S', 100, 100, 1); \
                     var mask = layer.Masks.addProperty('Mask'), other = layer.Masks.addProperty('Mask');";

#[test]
fn a_script_sets_the_attributes_of_one_mask() {
    let mut s = session();
    let o = ok(
        &mut s,
        &format!(
            r#"{MASKS}
            function all(m) {{ return [m.color, m.maskMotionBlur, m.maskFeatherFalloff, m.rotoBezier]; }}
            var before = all(other);
            mask.color = [1, 0, 0.2];
            mask.maskMotionBlur = MaskMotionBlur.ON;
            mask.maskFeatherFalloff = MaskFeatherFalloff.FFO_LINEAR;
            mask.rotoBezier = true;
            var set = mask.maskMotionBlur === MaskMotionBlur.ON && mask.maskFeatherFalloff === MaskFeatherFalloff.FFO_LINEAR;
            [mask.color, set, mask.rotoBezier, before[1] === MaskMotionBlur.SAME_AS_LAYER, before[2] === MaskFeatherFalloff.FFO_SMOOTH, before[3],
             JSON.stringify(all(other)) === JSON.stringify(before)]"#
        ),
    );
    assert_eq!(o.result, json!([[1, 0, 0.2], true, true, true, true, false, true]));
}

#[test]
fn a_wrong_mask_value_is_an_error() {
    for (code, message) in [
        ("mask.color = [1, 0]", "color"),
        ("mask.color = 'red'", "color"),
        ("mask.maskMotionBlur = 5", "Bad MaskMotionBlur value 5"),
        ("mask.maskFeatherFalloff = MaskMotionBlur.ON", "Bad MaskFeatherFalloff value"),
    ] {
        let error = run_code(&mut session(), &format!("{MASKS} {code}"), "test.jsx").error.unwrap_or_else(|| panic!("{code} was taken"));
        assert!(error.message.contains(message), "{code}: {}", error.message);
    }
}

#[test]
fn a_removed_mask_does_not_stand_for_another_one() {
    let o = ok(
        &mut session(),
        r#"
        var layer = app.project.items.addComp("C", 100, 100, 1, 1, 25).layers.addSolid([1, 1, 1], "S", 100, 100, 1), old = layer.Masks.addProperty("Mask");
        // As many masks as the number of the old one, so that number is also a position.
        while (layer.Masks.numProperties <= old.__uid) layer.Masks.addProperty("Mask");
        function state() {
          var all = [];
          for (var i = 1; i <= layer.Masks.numProperties; i++) {
            var m = layer.Masks.property(i);
            all.push([m.color, m.maskMode, m.inverted, m.locked, m.maskMotionBlur, m.maskFeatherFalloff, m.rotoBezier].join());
          }
          return all.join(";");
        }
        old.remove();
        var before = state(), taken = [];
        [["color", [1, 0, 0.2]], ["maskMode", MaskMode.SUBTRACT], ["inverted", true], ["locked", true], ["maskMotionBlur", MaskMotionBlur.ON],
         ["maskFeatherFalloff", MaskFeatherFalloff.FFO_LINEAR], ["rotoBezier", true]].forEach(function (a) {
          try { old[a[0]] = a[1]; taken.push(a[0]); } catch (e) {}
        });
        [taken, state() === before]
        "#,
    );
    assert_eq!(o.result, json!([[], true]));
}

/// The numbers are After Effects', as in docsforadobe/Types-for-Adobe.
#[test]
fn mask_values_have_after_effects_numbers() {
    let code = "[MaskMotionBlur.SAME_AS_LAYER, MaskMotionBlur.ON, MaskMotionBlur.OFF, MaskFeatherFalloff.FFO_SMOOTH, MaskFeatherFalloff.FFO_LINEAR]";
    assert_eq!(ok(&mut session(), code).result, json!([7012, 7013, 7014, 7212, 7213]));
}
