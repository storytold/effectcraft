//! `active`, `activeAtTime()`, `audioActive` and `audioActiveAtTime()` of a layer.

use serde_json::json;

use super::{ok, session};

const LAYERS: &str = r#"
var c = app.project.items.addComp("C", 100, 100, 1, 4, 25), sound = app.project.items.addComp("Sound", 100, 100, 1, 2, 25);
var a = c.layers.add(sound), b = c.layers.add(sound), text = c.layers.addText("T"), light = c.layers.addLight("L", [0, 0]);
function video() { return [a, b, text, light].map(function (l) { return l.active && l.activeAtTime(c.time); }); }
function audio() { return [a, b, text, light].map(function (l) { return l.audioActive && l.audioActiveAtTime(c.time); }); }
"#;

#[test]
fn a_layer_is_active_between_its_in_and_out_points() {
    let o = ok(
        &mut session(),
        &format!(
            r#"{LAYERS}
            a.outPoint = 1;
            function at(t) {{ return [a.activeAtTime(t), a.audioActiveAtTime(t)]; }}
            var times = [0, 0.96, 1, 3, -1, Infinity].map(at);
            c.time = 3;
            [times, a.active, a.audioActive, text.active]"#
        ),
    );
    let (on, off) = (json!([true, true]), json!([false, false]));
    assert_eq!(o.result, json!([[on, on, off, off, off, off], false, false, true]));
}

#[test]
fn solo_and_the_switches_decide_what_is_active() {
    let o = ok(
        &mut session(),
        &format!(
            r#"{LAYERS}
            var all = [video(), audio()];
            // A layer without sound hides the others and does not mute them.
            text.solo = true;
            all.push(video(), audio());
            text.solo = false; b.solo = true;
            all.push(video(), audio());
            b.audioEnabled = false;
            all.push(video(), audio());
            b.solo = false; a.enabled = false;
            all.push(video(), audio());
            all"#
        ),
    );
    assert_eq!(
        o.result,
        json!([
            [true, true, true, true],
            [true, true, false, false],
            [false, false, true, true],
            [true, true, false, false],
            [false, true, false, true],
            [false, true, false, false],
            [false, true, false, true],
            [true, false, false, false],
            [false, true, true, true],
            [true, false, false, false],
        ])
    );
}
