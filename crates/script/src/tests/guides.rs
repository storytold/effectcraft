//! The guides of a composition: `guides`, `addGuide()`, `setGuide()` and `removeGuide()`.

use serde_json::json;

use super::{ok, session};

const SHOW: &str = "function show(c) { return c.guides.map(function (g) { return [g.orientationType, g.positionType, g.position].join(); }); }";

#[test]
fn a_script_adds_moves_and_removes_guides() {
    let mut s = session();
    let o = ok(
        &mut s,
        &format!(
            r#"{SHOW}
            var c = app.project.items.addComp("C", 200, 100, 1, 1, 25), other = app.project.items.addComp("Other", 200, 100, 1, 1, 25);
            var added = [c.addGuide(1, 50), c.addGuide(0, 20), c.addGuide(0, 1e9)], all = show(c);
            c.setGuide(60.5, 0);
            c.removeGuide(1);
            [added, all, show(c), show(other)]"#
        ),
    );
    assert_eq!(o.result, json!([[0, 1, 2], ["1,0,50", "0,0,20", "0,0,100000"], ["1,0,60.5", "0,0,100000"], []]));
    // A percentage guide is given in pixels too.
    s.execute("view.convertGuides", json!({"comp": s.project.items.values().find(|i| i.name == "C").unwrap().id.0, "to": "percent"})).unwrap();
    assert_eq!(ok(&mut s, &format!("{SHOW} show(app.project.item(1))[0]")).result, json!("1,0,60.5"));
}

#[test]
fn a_wrong_guide_is_an_error_and_changes_nothing() {
    for change in [
        "c.addGuide(1, Infinity)",
        "c.addGuide(1)",
        "c.setGuide(10, 1)",
        "c.setGuide(NaN, 0)",
        "c.removeGuide(1)",
        "c.removeGuide(-1)",
        "c.removeGuide()",
        "c.setGuide(10, null)",
        "c.setGuide(null, 0)",
        "c.removeGuide('')",
        "c.removeGuide(' ')",
        "c.addGuide(1, null)",
    ] {
        let o = ok(
            &mut session(),
            &format!(
                "{SHOW} var c = app.project.items.addComp('C', 200, 100, 1, 1, 25), failed = false; c.addGuide(1, 50); \
                 try {{ {change}; }} catch (e) {{ failed = true; }} [failed, show(c)]"
            ),
        );
        assert_eq!(o.result, json!([true, ["1,0,50"]]), "{change}");
    }
}
