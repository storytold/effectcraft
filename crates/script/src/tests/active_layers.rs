//! `active`, `activeAtTime()`, `audioActive` and `audioActiveAtTime()` of a layer.

use serde_json::json;

use super::{ok, session};

const LAYERS: &str = r#"
var c = app.project.items.addComp("C", 100, 100, 1, 4, 25), sound = app.project.items.addComp("Sound", 100, 100, 1, 2, 25);
sound.layers.addSolid([1, 1, 1], "S", 100, 100, 1).Effects.addProperty("Tone");
function same(now, then) { if (now !== then) throw new Error("now " + now + ", at the time " + then); return now; }
var a = c.layers.add(sound), b = c.layers.add(sound), text = c.layers.addText("T"), light = c.layers.addLight("L", [0, 0]);
function video() { return [a, b, text, light].map(function (l) { return same(l.active, l.activeAtTime(c.time)); }); }
function audio() { return [a, b, text, light].map(function (l) { return same(l.audioActive, l.audioActiveAtTime(c.time)); }); }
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

#[test]
fn a_nested_comp_without_sound_is_not_audio_active() {
    let o = ok(
        &mut session(),
        &format!(
            r#"{LAYERS} var silent = c.layers.add(app.project.items.addComp("Silent", 100, 100, 1, 2, 25)), before = silent.audioActive;
            // As in the mixer, Solo on a silent nested comp still mutes the others.
            silent.solo = true;
            var soloed = [silent.audioActive].concat(audio());
            silent.solo = false;
            silent.Effects.addProperty("Tone");
            [before, soloed, silent.active, silent.audioActive]"#
        ),
    );
    assert_eq!(o.result, json!([false, [false, false, false, false, false], true, true]));
}

#[test]
fn the_active_camera_is_the_first_one_that_is_active() {
    let o = ok(
        &mut session(),
        &format!(
            r#"{LAYERS} var none = c.activeCamera, back = c.layers.addCamera("Back", [50, 50]), front = c.layers.addCamera("Front", [50, 50]);
            function name() {{ return c.activeCamera && c.activeCamera.name; }}
            var all = [none, name()];
            text.solo = true; all.push(name());
            front.outPoint = 1; c.time = 2; all.push(name());
            back.enabled = false; all.push(name());
            c.time = 0; all.push(name());
            all"#
        ),
    );
    assert_eq!(o.result, json!([null, "Front", "Front", "Back", null, "Front"]));
}
