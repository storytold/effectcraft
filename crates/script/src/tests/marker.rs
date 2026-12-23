//! Markers read by their time or comment, added with `addKey()`, and replaced on their frame.

use serde_json::json;

use super::{ok, session};
use crate::run_code;

const MARKERS: &str = "var comp = app.project.items.addComp('C', 100, 100, 1, 10, 25), layer = comp.layers.addSolid([1, 1, 1], 'S', 100, 100, 1); \
                       function mark(m) { m.setValueAtTime(4, new MarkerValue('beat')); m.setValueAtTime(6, new MarkerValue('end')); return m; }";

#[test]
fn a_script_finds_a_marker_by_time_or_comment() {
    for markers in ["layer.marker", "comp.markerProperty"] {
        let o = ok(
            &mut session(),
            &format!(
                "{MARKERS} var m = mark({markers}); [m.valueAtTime(4, true).comment, m.valueAtTime(5, true), m.keyTime('end'), m.keyValue('end').comment, m.keyTime(1)]"
            ),
        );
        assert_eq!(o.result, json!(["beat", null, 6, "end", 4]), "{markers}");
    }
    let error = run_code(&mut session(), &format!("{MARKERS} mark(layer.marker).keyTime('none')"), "test.jsx").error.expect("no such marker");
    assert!(error.message.contains("there is no marker with the comment \"none\""), "{}", error.message);
}

#[test]
fn add_key_adds_a_marker_and_keeps_one_that_is_there() {
    let o = ok(
        &mut session(),
        &format!("{MARKERS} var m = mark(layer.marker); [m.addKey(5), m.numKeys, m.addKey(4), m.numKeys, m.keyValue(1).comment, m.keyTime(2)]"),
    );
    assert_eq!(o.result, json!([2, 3, 1, 3, "beat", 5]));
}

#[test]
fn a_time_between_frames_means_the_marker_on_its_frame() {
    for markers in ["layer.marker", "comp.markerProperty"] {
        let o = ok(
            &mut session(),
            &format!(
                r#"{MARKERS} var m = mark({markers});
                m.setValueAtTime(1 / 3, new MarkerValue("first"));
                m.setValueAtTime(1 / 3, new MarkerValue("second"));
                var count = m.numKeys, comment = m.valueAtTime(1 / 3).comment, half = [m.addKey(1.02), m.addKey(1.02)];
                m.setValueAtKey(1, new MarkerValue("third"));
                [count, comment, half, m.numKeys, m.keyValue(1).comment]"#
            ),
        );
        assert_eq!(o.result, json!([3, "second", [2, 2], 4, "third"]), "{markers}");
    }
}
