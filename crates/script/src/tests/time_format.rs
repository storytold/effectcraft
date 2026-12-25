//! `timeToCurrentFormat()` and `currentFormatToTime()`: times in the project's display style.

use serde_json::json;

use super::{ok, session};
use crate::run_code;

#[test]
fn times_are_written_and_read_in_the_projects_display_style() {
    let mut s = session();
    let both = "[timeToCurrentFormat(2.5, 30), timeToCurrentFormat(2.5, 30, true), \
                currentFormatToTime(timeToCurrentFormat(2.5, 30), 30), currentFormatToTime(timeToCurrentFormat(2.5, 30, true), 30, true)]";
    assert_eq!(ok(&mut s, both).result, json!(["0:00:02:15", "0:00:02:15", 2.5, 2.5]));
    // Frames, numbered from 1: a time counts from there, a duration does not.
    ok(&mut s, "app.project.timeDisplayType = TimeDisplayType.FRAMES; app.project.framesCountType = FramesCountType.FC_START_1;");
    assert_eq!(ok(&mut s, both).result, json!(["00076", "00075", 2.5, 2.5]));
    s.execute_checked("file.projectSettings", json!({"timeDisplay": "feet35"})).unwrap();
    assert_eq!(ok(&mut s, both).result, json!(["0004+12", "0004+11", 2.5, 2.5]));
    for style in ["feet16", "feet35", "frames", "timecode"] {
        s.execute_checked("file.projectSettings", json!({"timeDisplay": style})).unwrap();
        let back = ok(
            &mut s,
            "[-2.5, 0, 2.5].map(function (t) { return [currentFormatToTime(timeToCurrentFormat(t, 30), 30), currentFormatToTime(timeToCurrentFormat(t, 30, true), 30, true)]; })",
        );
        assert_eq!(back.result, json!([[-2.5, -2.5], [0, 0], [2.5, 2.5]]), "{style}");
        let long = ok(&mut s, "[-1000000, 1000000].map(function (t) { return currentFormatToTime(timeToCurrentFormat(t, 120), 120); })");
        assert_eq!(long.result, json!([-1000000, 1000000]), "{style}");
        for text in ["--0:00:02:15", "+-5", "- -5", "-+0004+11"] {
            assert!(run_code(&mut s, &format!("currentFormatToTime('{text}', 30)"), "test.jsx").error.is_some(), "{style}: {text}");
        }
    }
    assert_eq!(ok(&mut s, "const timeToCurrentFormat = 1; timeToCurrentFormat").result, json!(1), "the names stay free");
}

#[test]
fn a_wrong_frame_rate_or_time_is_an_error() {
    let mut s = session();
    s.execute_checked("file.projectSettings", json!({"timeDisplay": "frames"})).unwrap();
    let far = "['100000001', '-100000001', '99900000'].map(function (n) { return timeToCurrentFormat(currentFormatToTime(n, 999), 999); }).concat(timeToCurrentFormat(0.0999, 10))";
    assert_eq!(ok(&mut s, far).result, json!(["100000001", "-100000001", "99900000", "00000"]));
    // The nearest frame starts beyond Tick::MAX. The last supported frame must still round-trip.
    let last = "var frame = timeToCurrentFormat(9077550.269328285, 662.203); [frame, timeToCurrentFormat(currentFormatToTime(frame, 662.203), 662.203)]";
    assert_eq!(ok(&mut s, last).result, json!(["6011181020", "6011181020"]));
    assert!(run_code(&mut s, "currentFormatToTime('999999999999999999', 30)", "test.jsx").error.is_some(), "a frame count out of range");
    s.execute_checked("file.projectSettings", json!({"timeDisplay": "timecode"})).unwrap();
    for (code, message) in [
        ("timeToCurrentFormat(1)", "frameRate must be a number"),
        ("timeToCurrentFormat(1, 0)", "frameRate must be from 1 to 999"),
        ("timeToCurrentFormat(1, Infinity)", "frameRate must be from 1 to 999"),
        ("timeToCurrentFormat(Infinity, 30)", "time must be a number"),
        ("currentFormatToTime('later', 30)", ""),
        ("currentFormatToTime('99999999999999999999', 30)", ""),
    ] {
        let error = run_code(&mut s, code, "test.jsx").error.unwrap_or_else(|| panic!("{code} gave a value"));
        assert!(error.message.contains(message), "{code}: {}", error.message);
    }
}
