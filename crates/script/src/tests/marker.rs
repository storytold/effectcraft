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

#[test]
fn a_change_takes_an_index_and_not_a_comment() {
    let o = ok(
        &mut session(),
        &format!(
            r#"{MARKERS} var m = layer.marker;
            m.setValueAtTime(4, new MarkerValue("2")); m.setValueAtTime(6, new MarkerValue("other"));
            m.setValueAtKey("2", new MarkerValue("changed"));
            var changed = [m.keyTime(1), m.keyValue(1).comment, m.keyTime(2), m.keyValue(2).comment];
            m.removeKey("1");
            [changed, m.numKeys, m.keyValue(1).comment]"#
        ),
    );
    assert_eq!(o.result, json!([[4, "2", 6, "changed"], 1, "changed"]));
}

#[test]
fn a_value_that_adds_a_marker_while_it_is_read_replaces_the_right_one() {
    let traps = ["Object.defineProperty(value, 'comment', { get: changed });", "value.comment = { toJSON: changed };"];
    for (change, trap) in ["m.setValueAtTime(6, value)", "m.setValueAtKey(2, value)"].into_iter().flat_map(|c| traps.map(|t| (c, t))) {
        let o = ok(
            &mut session(),
            &format!(
                r#"{MARKERS} var m = mark(layer.marker), value = new MarkerValue("");
                function changed() {{ m.setValueAtTime(1, new MarkerValue("added")); return "changed"; }}
                {trap}
                {change};
                var all = [];
                for (var i = 1; i <= m.numKeys; i++) all.push(m.keyTime(i) + m.keyValue(i).comment);
                all"#
            ),
        );
        assert_eq!(o.result, json!(["1added", "4beat", "6changed"]), "{change} {trap}");
    }
}

#[test]
fn a_marker_needs_a_finite_time() {
    for change in ["m.addKey(Infinity)", "m.addKey(-Infinity)", "m.setValueAtTime(Infinity, new MarkerValue('x'))"] {
        let o = ok(&mut session(), &format!("{MARKERS} var m = mark(layer.marker), e = ''; try {{ {change}; }} catch (x) {{ e = x.message; }} [e, m.numKeys]"));
        assert_eq!(o.result, json!(["time must be a finite number", 2]), "{change}");
    }
}

#[test]
fn a_layer_marker_before_0_is_found_and_stays_there() {
    let o = ok(
        &mut session(),
        &format!(
            r#"{MARKERS} var m = mark(layer.marker);
            layer.startTime = -6;
            var added = m.addKey(-2), before = m.keyTime(1);
            m.setValueAtKey(1, new MarkerValue("by index"));
            var all = [added, before, m.keyTime(1), m.keyValue(1).comment];
            m.setValueAtTime(-2, new MarkerValue("by time"));
            all.push(m.keyTime(1), m.keyValue(1).comment, m.numKeys);
            // Nothing is at -1, and the marker at 0 is where a new one would go.
            all.push(m.addKey(-1), m.keyValue(2).comment, m.numKeys);
            all"#
        ),
    );
    assert_eq!(o.result, json!([1, -2, -2, "by index", -2, "by time", 2, 2, "end", 2]));
}

#[test]
fn of_two_markers_on_a_frame_the_one_at_the_time_is_meant() {
    let o = ok(
        &mut session(),
        &format!(
            r#"{MARKERS} var m = comp.markerProperty;
            m.setValueAtTime(1, new MarkerValue("a")); m.setValueAtTime(1.04, new MarkerValue("b"));
            comp.frameRate = 10;
            var second = m.keyTime(2);
            m.setValueAtTime(second, new MarkerValue("changed"));
            [m.numKeys, second === m.keyTime(1), m.addKey(second), m.valueAtTime(second).comment, m.keyValue(1).comment, m.keyValue(2).comment]"#
        ),
    );
    assert_eq!(o.result, json!([2, false, 2, "changed", "a", "changed"]));
}
