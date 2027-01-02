//! `CompItem.resolutionFactor`: the composition's Resolution.

use effectcraft_engine::project::Resolution;
use serde_json::json;

use super::{ok, session};

#[test]
fn a_script_reads_and_sets_the_resolution_of_its_comp() {
    let mut s = session();
    let o = ok(
        &mut s,
        r#"
        var a = app.project.items.addComp("A", 100, 100, 1, 1, 25), b = app.project.items.addComp("B", 100, 100, 1, 1, 25);
        var before = a.resolutionFactor;
        a.resolutionFactor = [2, 2];
        var half = a.resolutionFactor;
        a.resolutionFactor = [7, 7];
        [before, half, a.resolutionFactor, b.resolutionFactor]
        "#,
    );
    assert_eq!(o.result, json!([[1, 1], [2, 2], [7, 7], [1, 1]]));
    let of = |name: &str| s.project.items.values().find(|i| i.name == name).and_then(|i| i.as_comp()).map(|c| c.resolution);
    assert_eq!((of("A"), of("B")), (Some(Resolution::Custom(7)), Some(Resolution::Auto)));
}

#[test]
fn a_resolution_the_comp_can_not_have_is_an_error() {
    for value in ["[2, 3]", "[0, 0]", "[41, 41]", "[1.5, 1.5]", "2", "['2', '2']", "null"] {
        let o = ok(
            &mut session(),
            &format!(
                "var c = app.project.items.addComp('A', 100, 100, 1, 1, 25), e = ''; c.resolutionFactor = [3, 3]; \
                 try {{ c.resolutionFactor = {value}; }} catch (x) {{ e = x.message; }} [e, c.resolutionFactor]"
            ),
        );
        assert_eq!(o.result, json!(["resolutionFactor must be two equal whole numbers from 1 to 40", [3, 3]]), "{value}");
    }
}
