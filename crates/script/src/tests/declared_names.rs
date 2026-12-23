//! A script's own `const`, `let`, `var` and functions with the name of something built in.

use serde_json::json;

use super::{ok, session};

#[test]
fn a_script_can_declare_a_name_that_is_built_in() {
    for name in ["alert", "app", "File", "Window", "BlendingMode", "MarkerValue"] {
        for kind in ["const", "let", "var"] {
            assert_eq!(ok(&mut session(), &format!("{kind} {name} = 1; {name}")).result, json!(1), "{kind} {name}");
        }
        assert_eq!(ok(&mut session(), &format!("function {name}() {{ return 1; }} {name}()")).result, json!(1), "function {name}");
    }
}

#[test]
fn a_declared_name_is_gone_in_the_next_script() {
    let mut s = session();
    ok(&mut s, "const app = 1; app");
    assert_eq!(ok(&mut s, "app.project.items.addComp('C', 100, 100, 1, 1, 25).name").result, json!("C"));
}
