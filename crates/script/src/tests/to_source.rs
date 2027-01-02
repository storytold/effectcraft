//! `toSource()` and `uneval()`: the code that makes a value again.

use serde_json::json;

use super::{ok, session};
use crate::run_code;

#[test]
fn to_source_gives_the_code_that_makes_a_value_again() {
    let mut s = session();
    let o = ok(
        &mut s,
        r#"
        var settings = { name: "In\"tro\n", size: [1920, -0.5, null, true], "two words": { on: false } };
        var self = { n: 1 }, layer = app.project.items.addComp("C", 10, 10, 1, 1, 25).layers.addNull(), keys = [];
        self.self = self;
        for (var k in { a: 1 }) keys.push(k);
        [
          settings.toSource(), JSON.stringify(eval(settings.toSource())) === JSON.stringify(settings),
          [1, [undefined]].toSource(), "a".toSource(), uneval("a"), (5).toSource(), uneval(-0), uneval(null), uneval(undefined),
          new Date(5).toSource(), /a+/gi.toSource(), (function (a) { return a; }).toSource(), self.toSource(),
          eval(new File("/tmp/a.txt").toSource()).fsName === new File("/tmp/a.txt").fsName, uneval({ layer: layer }), keys,
          Object.keys(eval(uneval(JSON.parse('{"__proto__":17,"ok":1}'))))
        ]"#,
    );
    assert_eq!(
        o.result,
        json!([
            r#"({name:"In\"tro\n", size:[1920, -0.5, null, true], "two words":{on:false}})"#,
            true,
            "[1, [undefined]]",
            r#"(new String("a"))"#,
            r#""a""#,
            "(new Number(5))",
            "-0",
            "null",
            "undefined",
            "(new Date(5))",
            "/a+/gi",
            "(function (a) { return a; })",
            "({n:1, self:{}})",
            true,
            "({layer:{}})",
            ["a"],
            ["__proto__", "ok"]
        ])
    );
}

#[test]
fn to_source_can_always_be_read_back() {
    let o = ok(
        &mut session(),
        r#"
        class MyText extends String {}
        class MyFile extends File {}
        var sparse = [1, , 3, ,], back = eval(uneval(sparse));
        [
          uneval({ name: "x", save() {}, max: Math.max, bound: function () {}.bind(1), twice: (n) => n * 2 }),
          eval(uneval({ twice: (n) => n * 2 })).twice(4), uneval(new MyText("a")), eval(uneval(new MyFile("/tmp/a"))) instanceof File,
          back.length, 1 in back, 3 in back, uneval([])
        ]"#,
    );
    let object = r#"({name:"x", save:undefined, max:undefined, bound:undefined, twice:((n) => n * 2)})"#;
    assert_eq!(o.result, json!([object, 8, r#"(new String("a"))"#, true, 4, false, false, "[]"]));
}

#[test]
fn a_script_can_have_its_own_uneval() {
    assert_eq!(ok(&mut session(), "const uneval = 1; uneval").result, json!(1));
}

#[test]
fn to_source_of_a_very_deep_object_is_an_error() {
    let mut s = session();
    let o = run_code(&mut s, "var a = []; for (var i = 0; i < 100000; i++) a = [a]; a.toSource()", "test.jsx");
    assert!(o.error.unwrap().message.contains("maximum stack size"));
}
