//! The global functions `getEnumAsString()` and `generateRandomNumber()`.

use serde_json::json;

use super::{ok, session};
use crate::run_code;

#[test]
fn get_enum_as_string_names_a_value() {
    let o = ok(
        &mut session(),
        r#"
        var layer = app.project.items.addComp("C", 100, 100, 1, 1, 25).layers.addSolid([1, 1, 1], "S", 100, 100, 1);
        layer.blendingMode = BlendingMode.SCREEN;
        [getEnumAsString(layer.blendingMode), getEnumAsString(BlendingMode.NORMAL), getEnumAsString(PropertyType.PROPERTY)]
        "#,
    );
    assert_eq!(o.result, json!(["BlendingMode.SCREEN", "BlendingMode.NORMAL", "PropertyType.PROPERTY"]));
    for value in ["1", "undefined", "'ADD'", "null", "false", "''", "[]", "String(BlendingMode.NORMAL)"] {
        let error = run_code(&mut session(), &format!("getEnumAsString({value})"), "test.jsx").error.unwrap_or_else(|| panic!("{value} has a name"));
        assert!(error.message.contains("is not an enum value"), "{value}: {}", error.message);
    }
}

#[test]
fn generate_random_number_is_from_0_to_1() {
    let code = "var all = [], last = null, same = 0;
                for (var i = 0; i < 100; i++) { var n = generateRandomNumber(); all.push(n >= 0 && n <= 1); if (n === last) same++; last = n; }
                [all.indexOf(false), same]";
    assert_eq!(ok(&mut session(), code).result, json!([-1, 0]));
}

#[test]
fn a_script_can_have_its_own_functions_of_these_names() {
    let code = "const generateRandomNumber = () => 4, getEnumAsString = () => 'mine'; [generateRandomNumber(), getEnumAsString()]";
    assert_eq!(ok(&mut session(), code).result, json!([4, "mine"]));
    let code = "function __enum() {} function __enumKey() {} getEnumAsString(BlendingMode.NORMAL)";
    assert_eq!(ok(&mut session(), code).result, json!("BlendingMode.NORMAL"));
}
