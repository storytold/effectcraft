use std::time::Instant;

mod deep_nesting;
mod fuzz;

use effectcraft_color::Label;
use effectcraft_keyframe::{Keyframe, ShapePath, TextDoc, Value};
use effectcraft_project::build::{self, Ids};
use effectcraft_project::{Comp, Expression, GroupKind, ItemId, ItemKind, Layer, LayerId, LayerSource, Marker, MaskMode, Project, PropGroup, Solid};
use effectcraft_render::{EvalCtx, NoFootage, RenderOpts, Renderer};
use effectcraft_time::{FrameRate, Tick};

use crate::{Expressions, check_syntax, eval_property, eval_standalone};

const ROT: &str = "transform/rotation";
const POS: &str = "transform/position";
const OPA: &str = "transform/opacity";

/// A 200×100, 30 fps, 10 s comp named "Main" with:
/// 1. "A": 20×20 red solid at (50, 40), slider effect = 42, rotation keyed 0→90 over 0–1 s
/// 2. "B": 40×40 blue solid at (100, 50)
/// 3. "Title": text layer "Hello"
/// 4. "Shape": shape layer with "Rectangle 1" (60×30 rect path, red fill)
///
/// plus an "Other" comp with one layer "Inner".
struct Fx {
    p: Project,
    cid: ItemId,
    a: LayerId,
    b: LayerId,
    title: LayerId,
    shape: LayerId,
}

fn solid(p: &mut Project, comp: &Comp, name: &str, color: [f32; 3], w: u32, h: u32) -> Layer {
    let sid = p.add_item(name, Label::Red, None, ItemKind::Solid(Solid { color, width: w, height: h, pixel_aspect: 1.0 }));
    build::layer(p, comp, name, LayerSource::Solid { item: sid }, (w, h), None)
}

fn group_push(p: &mut Project, f: impl FnOnce(&mut Ids) -> PropGroup) -> PropGroup {
    let mut next = p.next_id;
    let g = f(&mut Ids(&mut next));
    p.next_id = next;
    g
}

fn fx() -> Fx {
    let mut p = Project::default();
    let comp = Comp::new(200, 100, FrameRate::FPS_30, Tick::from_seconds_f64(10.0));
    let cid = p.add_item("Main", Label::Sandstone, None, ItemKind::Comp(comp.clone().into()));

    let mut a = solid(&mut p, &comp, "A", [1.0, 0.0, 0.0], 20, 20);
    a.props.prop_mut(POS).unwrap().value = Value::Vec3([50.0, 40.0, 0.0]);
    a.props.prop_mut(ROT).unwrap().keys = vec![Keyframe::new(Tick::ZERO, Value::Scalar(0.0)), Keyframe::new(secs(1.0), Value::Scalar(90.0))];
    let spec = effectcraft_effects::find("ec.control.slider").unwrap();
    let mut slider = group_push(&mut p, |ids| effectcraft_effects::instantiate(spec, ids, "Slider Control", [20.0, 20.0]));
    slider.prop_mut("slider").unwrap().value = Value::Scalar(42.0);
    a.props.sub_mut("effects").unwrap().children.push(slider.into());
    let mask = group_push(&mut p, |ids| build::mask(ids, "Mask 1", ShapePath::rect([10.0, 10.0], 10.0, 10.0), MaskMode::Add, [255, 0, 0]));
    a.props.sub_mut("masks").unwrap().children.push(mask.into());
    a.markers.push(Marker { time: secs(2.0), comment: "beat".into(), ..Default::default() });
    a.markers.push(Marker { time: secs(4.0), comment: "drop".into(), ..Default::default() });

    let mut b = solid(&mut p, &comp, "B", [0.0, 0.0, 1.0], 40, 40);
    b.switches.three_d = true;
    b.props.prop_mut("transform/rotationX").unwrap().value = Value::Scalar(30.0);
    b.props.prop_mut("transform/orientation").unwrap().value = Value::Vec3([1.0, 2.0, 3.0]);

    let mut title = build::layer(&mut p, &comp, "Title", LayerSource::Text, (200, 100), None);
    title.props.prop_mut("text/sourceText").unwrap().value = Value::Text(Box::new(TextDoc { text: "Hello".into(), size: 40.0, ..Default::default() }));
    title.props.prop_mut(POS).unwrap().value = Value::Vec3([20.0, 60.0, 0.0]);

    let mut shape = build::layer(&mut p, &comp, "Shape", LayerSource::Shape, (200, 100), None);
    let g = group_push(&mut p, |ids| {
        let rect = build::shape_rect(ids, [60.0, 30.0], [0.0, 0.0], 0.0);
        let fill = build::shape_fill(ids, [1.0, 0.0, 0.0, 1.0]);
        build::shape_group(ids, "Rectangle 1", vec![rect, fill])
    });
    shape.props.sub_mut("contents").unwrap().children.push(g.into());

    let ids = (a.id, b.id, title.id, shape.id);
    let c = p.comp_mut(cid).unwrap();
    c.layers = vec![a, b, title, shape].into();
    c.markers.push(Marker { time: secs(1.5), comment: "comp marker".into(), ..Default::default() });

    let other = Comp::new(64, 32, FrameRate::FPS_24, Tick::from_seconds_f64(3.0));
    let oid = p.add_item("Other", Label::Sandstone, None, ItemKind::Comp(other.clone().into()));
    let inner = solid(&mut p, &other, "Inner", [0.0, 1.0, 0.0], 64, 32);
    p.comp_mut(oid).unwrap().layers.push(inner);

    Fx { p, cid, a: ids.0, b: ids.1, title: ids.2, shape: ids.3 }
}

fn secs(s: f64) -> Tick {
    Tick::from_seconds_f64(s)
}

impl Fx {
    fn ev(&self, layer: LayerId, path: &str, text: &str, t: f64) -> Result<Value, String> {
        eval_standalone(&self.p, self.cid, layer, path, text, t)
    }
    /// Scalar result on layer A's rotation.
    fn num(&self, text: &str, t: f64) -> f64 {
        match self.ev(self.a, ROT, text, t) {
            Ok(v) => v.as_f64(),
            Err(e) => panic!("{text}: {e}"),
        }
    }
    /// Position result on layer A (3 components).
    fn pos(&self, text: &str, t: f64) -> [f64; 3] {
        match self.ev(self.a, POS, text, t) {
            Ok(v) => v.as_vec3(),
            Err(e) => panic!("{text}: {e}"),
        }
    }
    fn text(&self, text: &str, t: f64) -> String {
        match self.ev(self.title, "text/sourceText", text, t) {
            Ok(Value::Text(d)) => d.text,
            Ok(v) => panic!("{text}: not text: {v:?}"),
            Err(e) => panic!("{text}: {e}"),
        }
    }
    fn err(&self, text: &str) -> String {
        match self.ev(self.a, ROT, text, 0.0) {
            Ok(v) => panic!("{text}: expected an error, got {v:?}"),
            Err(e) => e,
        }
    }
    fn set_expr(&mut self, layer: LayerId, path: &str, text: &str) {
        let l = self.p.comp_mut(self.cid).unwrap().layer_mut(layer).unwrap();
        l.props.prop_mut(path).unwrap().expr = Some(Expression { text: text.into(), enabled: true });
    }
    fn layer_mut(&mut self, layer: LayerId) -> &mut Layer {
        self.p.comp_mut(self.cid).unwrap().layer_mut(layer).unwrap()
    }
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-6
}

macro_rules! assert_close {
    ($a:expr, $b:expr) => {{
        let (a, b): (f64, f64) = ($a, $b);
        assert!((a - b).abs() < 1e-6, "{} = {a}, expected {b}", stringify!($a));
    }};
    ($a:expr, $b:expr, $eps:expr) => {{
        let (a, b): (f64, f64) = ($a, $b);
        assert!((a - b).abs() < $eps, "{} = {a}, expected {b} ± {}", stringify!($a), $eps);
    }};
}

// ---- basics -----------------------------------------------------------------------------------

#[test]
fn value_is_the_keyframed_value() {
    let f = fx();
    assert_close!(f.num("value", 0.5), 45.0);
    assert_close!(f.num("value + 10", 1.0), 100.0);
}

#[test]
fn last_statement_is_the_result() {
    let f = fx();
    assert_close!(f.num("var x = 5;\nvar y = x * 2;\ny", 0.0), 10.0);
    assert_close!(f.num("x = 3; x + 1", 0.0), 4.0);
}

#[test]
fn if_else_blocks_end_in_a_value() {
    let f = fx();
    assert_close!(f.num("if (time > 1) { 10 } else { 20 }", 2.0), 10.0);
    assert_close!(f.num("if (time > 1) { 10 } else { 20 }", 0.0), 20.0);
    assert_close!(f.num("if (time > 1) 1; else if (time > 0.5) 2; else 3", 0.75), 2.0);
}

#[test]
fn functions_and_let_are_reusable_across_evaluations() {
    let f = fx();
    let e = "function sq(x) { return x * x }\nlet k = 2;\nconst j = 1;\nsq(time) * k + j";
    assert_close!(f.num(e, 3.0), 19.0);
    assert_close!(f.num(e, 2.0), 9.0);
}

#[test]
fn a_function_declaration_ends_at_its_brace_so_a_leading_minus_starts_a_new_statement() {
    // #3212: the array-math rewrite took `function … {…}\n-50 + 100` for one expression,
    // `(function … {…}) - 50 + 100`, which is NaN (and left the function undeclared).
    let f = fx();
    assert_close!(f.num("function same3212(x){ return x; }\n-50 + 100", 0.0), 50.0);
    // The declaration really declared the function (globals do not outlive one evaluation).
    assert_close!(f.num("function same3212(x){ return x; }\n-50 + 100;\nsame3212(7)", 0.0), 7.0);
    assert_close!(f.num("if (time >= 0) { function neg3212(x){ return -x; }\n-neg3212(4) }", 0.0), 4.0);
    // A function expression stays an operand: `function - 1` is NaN in JavaScript too.
    assert_close!(f.num("var g3212 = function(){ return 1; }\n- 1;\ntypeof g3212 == 'number' ? 5 : 6", 0.0), 5.0);
}

#[test]
fn an_expression_cannot_rebind_a_prelude_name_for_the_next_one() {
    let f = fx();
    // #2133: one runtime serves every expression on a thread and user code runs at global scope, so
    // a write to a prelude name used to outlive the expression that made it and poison every later
    // one — in this session's other projects too.
    assert_close!(f.num("Math.sin = function () { return 9 };\n1", 0.0), 1.0);
    assert_close!(f.num("Math.sin(Math.PI / 2) * 100", 0.0), 100.0);
    assert_close!(f.num("Object.prototype.leak = 9;\n2", 0.0), 2.0);
    assert_close!(f.num("({}).leak === undefined ? 1 : 0", 0.0), 1.0);
    // The runtime is one thread-local singleton, so a second project on this thread meets the same
    // objects: the isolation has to hold between projects, not only between the evaluations of one.
    let g = fx();
    assert_close!(g.num("Math.sin(Math.PI / 2) * 100", 0.0), 100.0);
    assert_close!(g.num("({}).leak === undefined ? 1 : 0", 0.0), 1.0);
}

/// The four ways a script can reach a global binding, against a prelude *function* rather than one
/// of the unqualified accessors: assignment, `var`, `delete` and `defineProperty`. The lock is
/// `writable: false, configurable: false`, and it is the second half of that pair that answers the
/// last two — a `delete` of a non-configurable property is false, and a `defineProperty` over one
/// is a `TypeError`. Asked for by a reviewer on #2176.
#[test]
fn a_prelude_function_survives_every_way_a_script_can_reach_its_binding() {
    let f = fx();
    // Assignment and `var`: silent, and the next expression still has the original.
    assert_close!(f.num("clamp = function () { return 777 };\n1", 0.0), 1.0);
    assert_close!(f.num("var clamp = 5;\n2", 0.0), 2.0);
    assert_close!(f.num("clamp(50, 0, 100)", 0.0), 50.0);
    // `delete` of a non-configurable binding answers false in sloppy mode rather than throwing.
    assert_close!(f.num("delete clamp ? 1 : 0", 0.0), 0.0);
    assert_close!(f.num("clamp(50, 0, 100)", 0.0), 50.0);
    assert_close!(f.num("typeof clamp === 'function' ? 1 : 0", 0.0), 1.0);
    // `defineProperty` over one is a `TypeError`, so this is the one route the user does see. The
    // expression fails; what it was reaching for is unchanged for the next one.
    assert!(f.err("Object.defineProperty(globalThis, 'clamp', { value: 5 })").contains("TypeError"));
    assert_close!(f.num("clamp(50, 0, 100)", 0.0), 50.0);
    // Reconfiguring it to writable is refused the same way, so the lock cannot be reopened.
    assert!(f.err("Object.defineProperty(globalThis, 'clamp', { writable: true })").contains("TypeError"));
    assert_close!(f.num("clamp = 7;\n3", 0.0), 3.0);
    assert_close!(f.num("clamp(50, 0, 100)", 0.0), 50.0);
    // A second project on the same thread-local runtime meets the same bindings.
    let g = fx();
    assert_close!(g.num("clamp(50, 0, 100)", 0.0), 50.0);
    assert_close!(g.num("typeof clamp === 'function' ? 1 : 0", 0.0), 1.0);
}

/// An expression may use a prelude or built-in name for its own variable, as in After Effects, where
/// each expression has its own globals: the lock that keeps one expression from rebinding `length`
/// for the next (#2133) used to drop the expression's own `var length = 5` too, with no error (#5087).
#[test]
fn an_expression_can_name_its_own_variable_after_a_locked_global() {
    let f = fx();
    // The table in #5087.
    assert_close!(f.num("var length=5; length*2", 0.0), 10.0);
    assert_close!(f.num("var ease=2; ease*3", 0.0), 6.0);
    assert_close!(f.num("var random=0.5; random", 0.0), 0.5);
    assert_close!(f.num("var add=1; add+1", 0.0), 2.0);
    assert_close!(f.num("var linear=function(){return 42;}; linear(0.5,0,1,0,10)", 0.0), 42.0);
    assert_close!(f.num("var Math = 2;\nMath * 3", 0.0), 6.0);
    // A `var` of a name that exists keeps its value, as in any JavaScript: before the assignment
    // the name is still the built-in, and a bare `var length;` changes nothing.
    assert_close!(f.num("var t = typeof length === 'function' ? 1 : 0;\nvar length = 1;\nt + length", 0.0), 2.0);
    assert_close!(f.num("var length;\nlength([3, 4])", 0.0), 5.0);
    // Assigned without `var`, by name, from a function, or step by step, it is the expression's too.
    assert_close!(f.num("length = 5;\nlength * 2", 0.0), 10.0);
    assert_close!(f.num("function f() { clamp = 3; }\nf();\nclamp", 0.0), 3.0);
    assert_close!(f.num("noise = 1;\nnoise++;\n++noise;\nnoise += 2;\nnoise", 0.0), 5.0);
    // Declared in a block, a `for` header or after a comma, also on the next line, it is still the
    // expression's.
    assert_close!(f.num("if (time >= 0) { var clamp = 4; }\nclamp", 0.0), 4.0);
    assert_close!(f.num("for (var ease = 0; ease < 3; ease++) {}\nease", 0.0), 3.0);
    assert_close!(f.num("var a = [1, 2], noise = 7;\nnoise + a[1]", 0.0), 9.0);
    assert_close!(f.num("var a = 1\n, length = 2;\nlength + a", 0.0), 3.0);
    assert_close!(f.num("var [random, b] = [6, 1];\nrandom + b", 0.0), 7.0);
    // A function's own `var` stays in the function: the expression still has the built-in.
    assert_close!(f.num("function f() { var length = 2; return length; }\nlength([3, 4]) + f()", 0.0), 7.0);
    assert_close!(f.num("var g = function () { var clamp = 1; return clamp; };\nclamp(50, 0, 10) + g()", 0.0), 11.0);
    // And none of it reaches the next expression (#2133).
    assert_close!(f.num("length([3, 4])", 0.0), 5.0);
    let builtins = ["length", "ease", "random", "add", "linear", "clamp", "noise"].map(|n| format!("typeof {n} === 'function'")).join(" && ");
    assert_close!(f.num(&format!("{builtins} && Math.round(1.6) === 2 ? 1 : 0"), 0.0), 1.0);
    assert_close!(f.num("linear(0.5, 0, 1, 0, 10)", 0.0), 5.0);
    // An expression that keeps such a name still has its errors on the user's lines.
    assert_eq!(f.err("var length = 1;\nfoo.bar + length"), "Error at line 2: ReferenceError: foo is not defined");
    assert!(f.err("var length = 1;\n5 +").starts_with("Error at line 2: SyntaxError"));
}

/// The rarer ways to write a name, and what a `with` scope must not change (review of #5087's fix).
#[test]
fn an_expression_keeps_a_built_in_name_however_it_writes_it() {
    let f = fx();
    // Written by a pattern, in parentheses, by a `for … of`/`in`, in a template's `${…}`, or named
    // with an escape, it is the expression's as well.
    assert_close!(f.num("[length] = [5];\nlength === 5 ? 1 : 0", 0.0), 1.0);
    assert_close!(f.num("({ ease, b: [random] } = { ease: 2, b: [3] });\nease + random", 0.0), 5.0);
    assert_close!(f.num("(length) = 5;\nlength === 5 ? 1 : 0", 0.0), 1.0);
    assert_close!(f.num("for (length of [5]) {}\nlength === 5 ? 1 : 0", 0.0), 1.0);
    assert_close!(f.num("for (clamp in { a: 1 }) {}\nclamp === 'a' ? 1 : 0", 0.0), 1.0);
    assert_close!(f.num("`${length = 5}`;\nlength === 5 ? 1 : 0", 0.0), 1.0);
    assert_close!(f.num("var \\u006cength = 5;\nlength === 5 ? 1 : 0", 0.0), 1.0);
    assert_close!(f.num("var l\\u{65}ngth = 5;\nlength === 5 ? 1 : 0", 0.0), 1.0);
    // A method defined under the name is still a method, and a private one is no write.
    assert_close!(f.num("var o = { ease() { return this === o ? 1 : 0; } };\nvar ease = 2;\no.ease() + ease", 0.0), 3.0);
    assert_close!(f.num("class C { #random() { return 4; } r() { return this.#random(); } }\nvar random = 1;\nnew C().r() + random", 0.0), 5.0);
    // A `with` of the expression's own still supplies its functions' receiver.
    assert_close!(f.num("var random = 1;\nvar o = { random: function () { return this === o ? 1 : 0; } };\nwith (o) { random() }", 0.0), 1.0);
    // A comment in a template's substitution is left alone.
    assert_close!(f.num("var random = 1;\n`${/* } */ 2}` * random", 0.0), 2.0);
    assert_close!(f.num("`${/* } */ length = 5}`;\nlength === 5 ? 1 : 0", 0.0), 1.0);
    assert_close!(f.num("`${// }\nlength = 5}`;\nlength === 5 ? 1 : 0", 0.0), 1.0);
    assert_close!(f.num("`${/}/.test('}') ? (length = 5) : 0}`;\nlength === 5 ? 1 : 0", 0.0), 1.0);
    assert_close!(f.num("`${'}'}${length = 5}`;\nlength === 5 ? 1 : 0", 0.0), 1.0);
    assert_close!(f.num("`${[...length] = [5]}`;\nlength[0] === 5 ? 1 : 0", 0.0), 1.0);
    assert_close!(f.num("`${// done.\nlength = 5}`;\nlength === 5 ? 1 : 0", 0.0), 1.0);
    // Like any `var`, the name cannot be deleted: the expression keeps its own after a `delete`.
    assert_close!(f.num("var length;\ndelete length ? 0 : 1", 0.0), 1.0);
    assert_close!(f.num("var length = 5;\ndelete length;\nlength = 6;\nlength === 6 ? 1 : 0", 0.0), 1.0);
    // The next expression still has the built-ins.
    assert_close!(f.num("length([3, 4]) + (typeof random === 'function' ? 1 : 0)", 0.0), 6.0);
}

/// A division after a member named like a keyword, and the unicode forms of a name that JavaScript
/// accepts, used to hide a write from the scan, so the write was dropped (review of #5087's fix).
#[test]
fn an_expression_keeps_a_built_in_name_after_a_keyword_member_or_a_unicode_form() {
    let f = fx();
    // `o.default / 2` divides: the `/` is no regex running on to the end of the line.
    assert_close!(f.num("var o={default:6}; var a=o.default/2; var length=5; length===5?1:0", 0.0), 1.0);
    assert_close!(f.num("var o={in:6}; var a=o?.in/2; length=5; a===3&&length===5?1:0", 0.0), 1.0);
    assert_close!(f.num("class C { #default = 6; h() { return this.#default/2; } } var a=new C().h(); var ease=2; a+ease", 0.0), 5.0);
    // A braced escape may have any number of digits (leading zeros), up to U+10FFFF.
    assert_close!(f.num("var \\u{000006C}ength=5; length===5?1:0", 0.0), 1.0);
    assert_close!(f.num("var l\\u{0000000065}ngth=5; length===5?1:0", 0.0), 1.0);
    // U+FEFF is white space in JavaScript, not part of a name.
    assert_close!(f.num("var \u{feff}length=5; length===5?1:0", 0.0), 1.0);
    assert_close!(f.num("\u{feff}ease\u{feff}=\u{feff}2; ease*3", 0.0), 6.0);
    // `of` is a name unless it follows a loop's target; a regex after that one still is a regex.
    assert_close!(f.num("var of=6; of/2; length=5; length===5?1:0", 0.0), 1.0);
    assert_close!(f.num("var a=0; for (var x of /b/.test('b') ? [1, 2] : []) a += x;\nvar length=5; a+length", 0.0), 8.0);
    assert_close!(f.num("var let=6; var a=let/2; length=5; a===3&&length===5?1:0", 0.0), 1.0);
}

/// A `}` in a comment or a regex in a template's substitution ends neither the substitution nor
/// the template, so the writes after them are found (review of #5087's fix).
#[test]
fn an_expression_keeps_a_built_in_name_after_a_comment_or_a_regex_in_a_template() {
    let f = fx();
    assert_close!(f.num("`${/* { */ 0}`; length = 5; length === 5 ? 1 : 0", 0.0), 1.0);
    assert_close!(f.num("`${// {\n0}`; length = 5; length === 5 ? 1 : 0", 0.0), 1.0);
    assert_close!(f.num("`${/* } */ '`', length=5}`; length === 5 ? 1 : 0", 0.0), 1.0);
    assert_close!(f.num("`${/[/*]/.test('*') ? 'a' : 'b'}`; length = 5; length === 5 ? 1 : 0", 0.0), 1.0);
    assert_close!(f.num("`${'a/b'.replace(/\\//g, '-')}`; length = 5; length === 5 ? 1 : 0", 0.0), 1.0);
    // A regex after a keyword that takes an operand, or an operator, hides its `/*` too.
    assert_close!(f.num("`${typeof /[/*]/}`; ([1, 2] + [3, 4])[0]", 0.0), 4.0);
    assert_close!(f.num("`${typeof /[/*]/}`; length = 5; length === 5 ? 1 : 0", 0.0), 1.0);
    assert_close!(f.num("`${'a' + /[/*]/.source}`; length = 5; length === 5 ? 1 : 0", 0.0), 1.0);
}

/// A regex statement after an `if (…)` in a template's `${…}`: its `/*` starts no comment, so the
/// array sum after the template is still elementwise.
#[test]
fn array_maths_works_after_a_template_with_a_regex_after_a_control_header() {
    let f = fx();
    assert_close!(f.num("`${(()=>{if(1)/[/*]/;})()}`;\nNumber(([1,2]+[3,4])[0])", 0.0), 4.0);
}

/// A regex statement after a block: whatever it holds (`//`, a backtick, `}`), it is a regex, not a
/// division, so the array sum after the template is still elementwise.
#[test]
fn array_maths_works_after_a_template_with_a_regex_after_a_block() {
    let f = fx();
    for re in ["/[//]/", "/[`]/", "/}/", "/\\//", "/[/*]/"] {
        assert_close!(f.num(&format!("`${{(()=>{{if(1){{}} {re}.test('a');}})()}}`;\nNumber(([1,2]+[3,4])[0])"), 0.0), 4.0);
        assert_close!(f.num(&format!("`${{(()=>{{try{{}}catch(e){{}} {re}.test('a');}})()}}`;\nNumber(([1,2]+[3,4])[0])"), 0.0), 4.0);
    }
    // Every reported way to put a regex where a value looks to have ended (#5276).
    for code in [
        "(()=>{ a: {} /[//]/.test(''); })()",
        "[.../[//]/.source]",
        "(()=>{ function f() {} /[/*]/; })()",
        "(()=>{ class A {} /[/*]/; })()",
        "(()=>{ if(1){} /[/*]/; })()",
        "(()=>{ var o = {class: 'a'}; if (1) {} /[//]/.test(''); })()",
        "(()=>{ class A { function = 1 } if (1) {} /[//]/.test(''); })()",
        "(()=>{ class A { static class = 2 } if (1) {} /[//]/.test(''); })()",
    ] {
        assert_close!(f.num(&format!("`${{{code}}}`; '*/'; Number(([1,2]+[3,4])[0])"), 0.0), 4.0);
        // Its own write of a locked name is found too.
        assert_close!(f.num(&format!("`${{{code}}}`; '*/'; length = 5; length === 5 ? 1 : 0"), 0.0), 1.0);
    }
    assert_close!(f.num("`${(()=>{switch(1){case 1:{} /[//]/.test('');}})()}`; Number(([1,2]+[3,4])[0])", 0.0), 4.0);
    // `await` and `yield` in and out of their functions.
    assert_close!(f.num("(async()=>{})(); var await = 10; await / (length = 5) / 2; length === 5 ? 1 : 0", 0.0), 1.0);
    for g in ["function /*c*/ *g", "function* /*c*/ g", "function* \\u0067"] {
        assert_close!(f.num(&format!("{g}(){{yield /a+b/.test('ab')}} g().next().value ? 1 : 0"), 0.0), 1.0);
    }
    assert_close!(f.num("var of, n = 0; for (of of /a+b/.exec('ab') || []) n++; n", 0.0), 1.0);
    // An object or a function body is followed by a division.
    assert_close!(f.num("`${({}).x / 2}${({a: 1}).a / 2}${(function(){}).length / 2}`;\nNumber(([1,2]+[3,4])[0])", 0.0), 4.0);
    // Each division gives its value (JavaScript's: 1 / 2 = 0.5, a function of two parameters / 2 = 1).
    assert_close!(f.num("Number(`${({a: 1}).a / 2}${((a, b) => 0).length / 2}`)", 0.0), 0.51);
}

/// A write in a template, after a regex that `yield` or `await` takes for its operand, is the
/// expression's own: the regex's `}` ends no substitution.
#[test]
fn a_write_after_a_regex_in_a_generator_or_an_async_function_is_the_expressions_own() {
    let f = fx();
    assert_close!(f.num("function* g(){ `${yield /}/ ? (length = 5) : 0}`; }\nvar it = g(); it.next(); it.next(true);\nlength === 5 ? 1 : 0", 0.0), 1.0);
    assert_close!(f.num("async function f(){ `${false ? await /}/ : (length = 5)}`; }\nf();\nlength === 5 ? 1 : 0", 0.0), 1.0);
}

/// An object's key named `class` or `function` declares nothing: a regex after the next block is
/// still a regex, and the array sum after the template is elementwise.
#[test]
fn array_maths_works_after_a_template_after_an_object_key_named_class_or_function() {
    let f = fx();
    for key in ["class", "function"] {
        assert_close!(
            f.num(&format!("`${{(() => {{ var o = {{{key}: 'a'}}; if (1) {{}} /[//]/.test('/'); }})()}}`; '*/'; Number(([1,2]+[3,4])[0])"), 0.0),
            4.0
        );
    }
}

/// A name written with an escape is no keyword, so a `/` after it in a template divides.
#[test]
fn array_maths_works_after_a_template_with_an_escaped_name() {
    let f = fx();
    for name in ["o.\\u{61}typeof", "o.\\u0061typeof"] {
        assert_close!(f.num(&format!("var o = {{atypeof: 6}};\n`${{{name} / 2}}`;\nNumber(([1,2]+[3,4])[0])"), 0.0), 4.0);
        assert_close!(f.num(&format!("var o = {{atypeof: 6}};\nNumber(`${{{name} / 2}}`) + (length = 5, length === 5 ? 1 : 0)"), 0.0), 4.0);
    }
    assert_close!(f.num("var of = 6\nof/2; length = 5; length === 5 ? 1 : 0", 0.0), 1.0);
}

/// `await` and `yield` are names outside an `async` function and a generator: the `/` after one
/// divides, and does not run on to the end of the line, hiding the end of the template.
#[test]
fn array_maths_works_after_a_template_with_await_or_yield_as_a_name() {
    let f = fx();
    for w in ["await", "yield"] {
        assert_close!(f.num(&format!("var {w}=6; `${{{w} / 2}}`; Number(([1,2]+[3,4])[0])"), 0.0), 4.0);
        assert_close!(f.num(&format!("var {w}=6; {w} / 2;\n([1,2]+[3,4])[0]"), 0.0), 4.0);
        assert_close!(f.num(&format!("var {w}=6; `${{{w} / 2}}`; length = 5; length === 5 ? 1 : 0"), 0.0), 1.0);
    }
}

/// A loop whose target is a member named like a keyword is followed by a regex, not a division.
#[test]
fn a_regex_after_a_keyword_named_loop_target_is_a_regex() {
    let f = fx();
    assert_close!(f.num("var o = { default: 0 }, n = 0;\nfor (o.default of /a+b/.test('ab') ? [1] : []) n++;\nn", 0.0), 1.0);
    assert_close!(f.num("var o = { in: 0 }, n = 0;\nfor (o.in of /a+b/.test('ab') ? [1] : []) n++;\nn", 0.0), 1.0);
}

/// A regex or a division right where a statement, an arrow function or a class's name starts or
/// ends keeps its meaning.
#[test]
fn a_slash_after_the_end_of_a_statement_or_a_function_keeps_its_meaning() {
    let f = fx();
    assert_close!(f.num("var n = 0;\nfor (var let of /a+b/.exec('ab') || []) n++;\nn", 0.0), 1.0);
    assert_close!(f.num("`${(()=>{return\n{} /[//]/;})()}`; Number(([1,2]+[3,4])[0])", 0.0), 4.0);
    assert_close!(f.num("`${(()=>{a: while(true){break a\n/[//]/;}})()}`; Number(([1,2]+[3,4])[0])", 0.0), 4.0);
    assert_close!(f.num("`${(function*(){ ({1.0(yield=10,a=yield / ({x:1}).x) {}}); })()}`; Number(([1,2]+[3,4])[0])", 0.0), 4.0);
    let parameters = "function* g() {\n    function f(yield=10, a=yield / (length=5) / 2) {}\n    f();\n}\ng().next();\nlength === 5 ? 1 : 0";
    assert_close!(f.num(parameters, 0.0), 1.0);
    assert_close!(f.num("var await = 10;\nfalse ? async x => x : await / (length = 5) / 2;\nlength === 5 ? 1 : 0", 0.0), 1.0);
    assert_close!(f.num("function* g() {\n    class C { [yield /a+b/.test('ab')]() {} }\n}\ng().next().value ? 1 : 0", 0.0), 1.0);
}

/// A comment between a member named like a keyword and its `.` leaves it a member: the `/` after
/// it divides and does not hide the rest of the source from the scan.
#[test]
fn a_division_after_a_commented_keyword_member_in_a_template_is_a_division() {
    let f = fx();
    assert_close!(f.num("var o = { typeof: 6 };\n`${o./*c*/typeof / 2}`; length = 5; length === 5 ? 8 / 2 : 0", 0.0), 4.0);
    assert_close!(f.num("`${1..typeof / 2}`; Number(([1,2]+[3,4])[0])", 0.0), 4.0);
    assert_eq!(f.text("`${1..typeof / 2}`", 0.0), "NaN");
    assert_eq!(f.text("length = 5; `${1..typeof / 2}`", 0.0), "NaN");
    assert_close!(f.num("`${1..typeof / 2}`; length = 5; length === 5 ? 8 / 2 : 0", 0.0), 4.0);
    assert_close!(f.num("var o = { typeof: 6 };\n`${o.// c\ntypeof / 2}`; length = 5; length === 5 ? 8 / 2 : 0", 0.0), 4.0);
    assert_close!(f.num("var o = { typeof: 6 };\n`${o./*c*/typeof / 2}`; ([1, 2] + [3, 4])[0]", 0.0), 4.0);
    // A `/*` in a string before the member is no comment.
    let routes = "var routes = { '/*': { default: 6 } };\n";
    assert_close!(f.num(&format!("{routes}`${{routes[\"/*\"]./*c*/default / 2}}`; length = 5; length === 5 ? 8 / 2 : 0"), 0.0), 4.0);
    assert_close!(f.num(&format!("{routes}`${{routes[\"/*\"]./*c*/default / 2}}`; ([1, 2] + [3, 4])[0]"), 0.0), 4.0);
}

/// The text of a template inside a `${…}` is text: a `//` in a URL there must not end the outer
/// template's token at the end of the source, which left the code after it without array maths.
#[test]
fn array_maths_works_after_a_template_that_nests_one_with_a_slash_in_its_text() {
    let f = fx();
    assert_close!(f.num("var s = `${`http://x`}`;\n([1, 2] + [3, 4])[0]", 0.0), 4.0);
    assert_close!(f.num("var s = `${`a /* b`}`;\n([1, 2] * 2)[1]", 0.0), 4.0);
    assert_close!(f.num("var s = `${`it's`}`;\nvar length = 5;\n([1, 2] + [3, 4])[1] + length", 0.0), 11.0);
}

/// What the `with` scope of an expression that writes a locked name must leave as it was.
#[test]
fn an_expression_with_its_own_built_in_name_keeps_its_other_bindings() {
    let f = fx();
    // A function declared under a built-in's name, and a `const` of one, are the expression's.
    assert_close!(f.num("var ease=2; function linear(){return 43;} linear()+ease", 0.0), 45.0);
    assert_close!(f.num("var ease=2; const length=5; length+ease", 0.0), 7.0);
    // Each run of the same (cached) script starts from the built-in, not from the last run's value.
    for text in [
        "var n = typeof length === 'function' ? 1 : length + 1;\nvar length = n;\nlength",
        "ease = typeof ease === 'function' ? 1 : ease + 1;\nease",
        "`${random = typeof random === 'function' ? 1 : random + 1}`;\nrandom",
    ] {
        for _ in 0..3 {
            assert_close!(f.num(text, 0.0), 1.0);
        }
    }
}

/// Which mode a write is silent in decides what the user sees, and the answer is that an expression
/// cannot reach strict mode at all: `Runtime::script` wraps the text in `try{…}catch(__e){throw __e}`,
/// so a `"use strict"` the user writes is an expression statement inside a block rather than a
/// directive prologue, and has no effect. A failed write is therefore always the silent kind.
/// Asked for by a reviewer on #2176.
#[test]
fn a_use_strict_in_an_expression_is_inert_so_a_refused_write_stays_silent() {
    let f = fx();
    assert_close!(f.num("\"use strict\";\nlinear = function () { return 777 };\n50", 0.0), 50.0);
    assert_close!(f.num("linear(time, 0, 1, 0, 100)", 0.0), 0.0);
    // The directive is inert rather than honoured: in strict mode an assignment to an undeclared
    // name is a ReferenceError, and here it quietly creates a global instead.
    assert_close!(f.num("\"use strict\";\nundeclared_global = 5;\nundeclared_global", 0.0), 5.0);
    // Which is also why the refused write above cannot be made to report itself by the user: the
    // only mode an expression runs in is the one where it is dropped.
    assert_close!(f.num("\"use strict\";\ntypeof linear === 'function' ? 1 : 0", 0.0), 1.0);
}

/// The same leak, reached through the objects instead of the names: a prelude constructor keeps its
/// methods on its `prototype`, the prelude itself calls `Array.isArray` and `Object.setPrototypeOf`
/// while it answers an expression, and `thisProject` is reachable surface that holds no function at
/// all (#2133).
#[test]
fn an_expression_cannot_tamper_with_a_prelude_object_for_the_next_one() {
    let f = fx();
    // An unqualified name is an accessor, so it takes a `defineProperty` or a `delete` rather than
    // an assignment; the setter an assignment goes through writes per-evaluation state.
    assert_close!(f.num("try { Object.defineProperty(globalThis, 'width', { value: 777 }) } catch (e) {}\n1", 0.0), 1.0);
    assert_close!(f.num("delete width;\n2", 0.0), 2.0);
    assert_close!(f.num("width", 0.0), 20.0);
    assert_close!(f.num("Comp.prototype = {};\n3", 0.0), 3.0);
    assert_close!(f.num("Comp.prototype.leak = 9;\n4", 0.0), 4.0);
    assert_close!(f.num("thisComp.width", 0.0), 200.0);
    // `add` reads its arguments through `Array.isArray`, and reaching an effect builds a group with
    // `Object.setPrototypeOf`, so a replacement for either would change the answers below.
    assert_close!(f.num("Array.isArray = function () { return false };\n5", 0.0), 5.0);
    assert_close!(f.num("Object.setPrototypeOf = function (o) { return o };\n6", 0.0), 6.0);
    assert_close!(f.num("add([1, 2], [3, 4])[0]", 0.0), 4.0);
    assert_close!(f.num("effect(\"Slider Control\")(\"Slider\")", 0.0), 42.0);
    assert_close!(f.num("thisProject = 5;\nthisProject.leak = 9;\n7", 0.0), 7.0);
    assert_close!(f.num("typeof thisProject === 'object' && thisProject.leak === undefined ? 1 : 0", 0.0), 1.0);
}

/// `Math` and `JSON` are namespaces rather than prototypes: nothing inherits from them, so the
/// prelude freezes them plainly instead of turning every method into a shadowable accessor, which
/// would put a getter call on every `Math.sin` of a per-frame expression for a shadowing no object
/// can do. They still cannot be rewritten, through a member or through the binding (#2176).
#[test]
fn math_and_json_are_frozen_and_cannot_be_replaced_for_the_next_expression() {
    let f = fx();
    assert_close!(f.num("Object.isFrozen(Math) && Object.isFrozen(JSON) ? 1 : 0", 0.0), 1.0);
    // Plain data properties, not the accessor repair: the hot path reads the native method directly.
    assert_close!(f.num("'value' in Object.getOwnPropertyDescriptor(Math, 'sin') ? 1 : 0", 0.0), 1.0);
    assert_close!(f.num("'value' in Object.getOwnPropertyDescriptor(JSON, 'stringify') ? 1 : 0", 0.0), 1.0);
    // A member write is dropped in silence, and the next expression still has the original.
    assert_close!(f.num("Math.sin = function () { return 9 }; Math.max = function () { return -1 };\n1", 0.0), 1.0);
    assert_close!(f.num("Math.sin(Math.PI / 2) * 100 + Math.max(3, 7)", 0.0), 107.0);
    assert_close!(f.num("JSON.stringify = function () { return 'x' }; JSON.parse = null;\n2", 0.0), 2.0);
    assert_close!(f.num("JSON.stringify(JSON.parse('[1,2]')) === '[1,2]' ? 1 : 0", 0.0), 1.0);
    assert_close!(f.num("Math.leak = 5; JSON.leak = 6;\n3", 0.0), 3.0);
    assert_close!(f.num("Math.leak === undefined && JSON.leak === undefined ? 1 : 0", 0.0), 1.0);
    assert_close!(f.num("delete Math.floor ? 1 : 0", 0.0), 0.0);
    assert!(f.err("Object.defineProperty(Math, 'floor', { value: 5 })").contains("TypeError"));
    // The bindings are locked too: assignment, `var` and `delete` leave both in place.
    assert_close!(f.num("Math = { sin: function () { return 9 } }; JSON = null;\n4", 0.0), 4.0);
    assert_close!(f.num("var Math = 5; var JSON = 6;\n5", 0.0), 5.0);
    assert_close!(f.num("delete Math || delete JSON ? 1 : 0", 0.0), 0.0);
    assert_close!(f.num("Math.floor(2.7) + JSON.parse('3')", 0.0), 5.0);
    // A second project on the same thread-local runtime meets the same objects.
    let g = fx();
    assert_close!(g.num("Math.sin(Math.PI / 2) * 100", 0.0), 100.0);
    assert_close!(g.num("JSON.stringify([1]) === '[1]' ? 1 : 0", 0.0), 1.0);
}

/// Closing the prototypes must not cost an expression its own objects: once an inherited data
/// property is non-writable, an assignment meaning to shadow it on an instance is dropped in sloppy
/// mode rather than creating an own property, and using an object as a dictionary runs into exactly
/// those names (#2133).
#[test]
fn an_expression_can_shadow_an_inherited_name_on_its_own_object() {
    let f = fx();
    assert_close!(f.num("var o = {}; o.toString = function () { return 'x' }; o.toString() === 'x' ? 1 : 0", 0.0), 1.0);
    // The shared prototype itself still cannot be written through, which is the point of freezing.
    assert_close!(f.num("Object.prototype.toString = function () { return 'z' };\n1", 0.0), 1.0);
    assert_close!(f.num("({}).toString() === 'z' ? 0 : 1", 0.0), 1.0);
}

/// The names an expression shadows are not only `Object.prototype`'s: giving one array its own
/// `map` or one function its own `call` is ordinary JavaScript, and a prototype frozen without the
/// repair takes it away. The two halves fail differently, which is why both are checked here —
/// `map` throws, while `push` silently runs the native method and returns its answer, so an
/// expression using it keeps working and quietly computes something
/// else (#2133).
#[test]
fn an_expression_can_shadow_an_inherited_method_on_its_own_array_or_function() {
    let f = fx();
    assert_close!(f.num("var a = []; a.map = function () { return 42 }; a.map()", 0.0), 42.0);
    // `push` returned the native length before the repair.
    assert_close!(f.num("var a = [1]; a.push = function () { return 99 }; a.push(2)", 0.0), 99.0);
    assert_close!(f.num("var a = [1]; a.push = function () { return 99 }; a.push(2); a.length", 0.0), 1.0);
    assert_close!(f.num("var fn = function () {}; fn.call = function () { return 7 }; fn.call()", 0.0), 7.0);
    // A symbol key on a prototype the loop reaches goes the same way.
    assert_close!(f.num("var a = [1]; a[Symbol.toPrimitive] = function () { return 11 }; +a", 0.0), 11.0);
    // Reading an unshadowed method still answers with the native one, through the repair.
    assert_close!(f.num("[1, 2, 3].map(function (x) { return x * 2 })[2]", 0.0), 6.0);
    // The shared prototype itself still cannot be written through, which is the point of freezing.
    assert_close!(f.num("Array.prototype.map = function () { return 0 };\n1", 0.0), 1.0);
    assert_close!(f.num("[1].map(function (x) { return x + 1 })[0]", 0.0), 2.0);
    assert_close!(f.num("Function.prototype.call = function () { return 0 };\n1", 0.0), 1.0);
    assert_close!(f.num("(function () { return 4 }).call(null)", 0.0), 4.0);
}

/// `name` and `message` on an error's prototype are the one exception to the repair, because the
/// host reads both off a thrown object to render it and has no context to call a getter with, nor
/// anywhere safe to call one: formatting happens after the evaluation's time budget stops being
/// checked. What matters is that the message still names the error and the line, and that the
/// assignment the exception costs is dropped in silence rather than failing the expression (#2133).
#[test]
fn an_error_still_renders_with_its_name_and_the_users_line() {
    let f = fx();
    // The write the exception costs: a no-op, not a throw, and the next statement still runs.
    assert_close!(f.num("var e = new Error('x'); e.name = 'MyError'; 1", 0.0), 1.0);
    assert_close!(f.num("var e = new Error('x'); e.name === 'Error' ? 1 : 0", 0.0), 1.0);
    // An own `message` is the instance's, so it is untouched by any of this.
    assert_close!(f.num("new Error('x').message === 'x' ? 1 : 0", 0.0), 1.0);
    // The prototype itself still cannot be rebound for the next expression, which is the point.
    assert_close!(f.num("Error.prototype.name = 'Hacked';\n1", 0.0), 1.0);
    assert_close!(f.num("new Error('x').name === 'Error' ? 1 : 0", 0.0), 1.0);
    // A getter the expression installs on its own error is reached through its own property, so it
    // never goes near the host's read of the prototype.
    assert_close!(f.num("var e = new Error('x'); Object.defineProperty(e, 'name', { get: function () { return 'Own' } }); e.name === 'Own' ? 1 : 0", 0.0), 1.0);
}

/// The repair must not turn a dropped assignment into a failed expression: in sloppy mode a write
/// to a frozen target is ignored, and the setter runs for every receiver that inherits the name,
/// including the other frozen prototypes and an object the expression froze itself.
#[test]
fn assigning_a_repaired_name_on_a_frozen_object_is_dropped_not_an_error() {
    let f = fx();
    // `hasOwnProperty` is `Object.prototype`'s, so this runs the repaired setter with a frozen
    // `Array.prototype` as the receiver.
    assert_close!(f.num("Array.prototype.hasOwnProperty = function () { return true };\n1", 0.0), 1.0);
    assert_close!(f.num("[].hasOwnProperty('length') ? 1 : 0", 0.0), 1.0);
    // The prelude freezes these, and each inherits the repaired names.
    assert_close!(f.num("Math.toString = function () { return 'm' };\n2", 0.0), 2.0);
    assert_close!(f.num("thisProject.toLocaleString = 4;\n4", 0.0), 4.0);
    // An object the expression froze itself behaves as it does outside the prelude.
    assert_close!(f.num("var s = {}; Object.seal(s); s.constructor = 6;\n6", 0.0), 6.0);
    // Still a no-op where it has to be, and still working where it has to work.
    assert_close!(f.num("({}).toString() === '[object Object]' ? 1 : 0", 0.0), 1.0);
    assert_close!(f.num("var k = {}; k.toString = function () { return 'y' }; k.toString() === 'y' ? 1 : 0", 0.0), 1.0);
    // A primitive target boxes into a throwaway wrapper, and `null` is not extensible, which is why
    // the receiver check alone is enough.
    assert_close!(f.num("'abc'.toString = function () { return 'q' };\n7", 0.0), 7.0);
    assert_close!(f.num("(5).constructor = 8;\n8", 0.0), 8.0);
}

/// The repaired name is an accessor standing in for a data property, and an accessor is handed the
/// receiver while a data property has the receiver's own property consulted first, so the setter
/// has to do that itself or the substitution shows through. An ordinary assignment finds the own
/// property and never reaches the setter, so these call it with the receiver directly, which is
/// what `Reflect.set(Object.prototype, name, v, o)` would do; `Reflect` is not available to
/// expressions. Every expected value is what that `Reflect.set` answers in node, where the name
/// is still the data property this one stands in for.
#[test]
fn the_repair_answers_a_write_as_the_data_property_it_replaced_would() {
    let f = fx();
    let set = "var put = Object.getOwnPropertyDescriptor(Object.prototype, 'toString').set;";
    // An own writable property is updated in place, even when the receiver takes no new ones.
    assert_close!(f.num(&format!("{set} var o = {{ toString: 1 }}; Object.preventExtensions(o); put.call(o, 2); o.toString"), 0.0), 2.0);
    assert_close!(f.num(&format!("{set} var o = {{ toString: 1 }}; put.call(o, 2); o.toString"), 0.0), 2.0);
    // ... and keeps the attributes it had, rather than being redefined as a fresh enumerable one.
    assert_close!(
        f.num(
            &format!(
                "{set} var o = {{}}; Object.defineProperty(o, 'toString', {{ value: 1, writable: true, enumerable: false, configurable: true }});
                 put.call(o, 2); Object.getOwnPropertyDescriptor(o, 'toString').enumerable ? 1 : 0"
            ),
            0.0
        ),
        0.0
    );
    // An own non-writable property drops the write instead of being overwritten.
    assert_close!(
        f.num(
            &format!(
                "{set} var o = {{}}; Object.defineProperty(o, 'toString', {{ value: 1, writable: false, enumerable: false, configurable: true }});
                 put.call(o, 2); o.toString"
            ),
            0.0
        ),
        1.0
    );
    // Writing through the prototype itself changes nothing for anyone.
    assert_close!(f.num(&format!("{set} put.call(Object.prototype, 2); ({{}}).toString === undefined ? 0 : 1"), 0.0), 1.0);
    // An ordinary assignment finds the own property first and never reaches the setter at all.
    assert_close!(f.num("var o = { toString: 1 }; o.toString = 2; o.toString", 0.0), 2.0);
}

/// `for…of`, destructuring and spread all go through the iterator intrinsics, and those are the
/// `prototype` of no global function, so freezing what the globals reach never touched them (#2133).
#[test]
fn an_expression_cannot_poison_iteration_for_the_next_one() {
    let f = fx();
    assert_close!(f.num("Object.getPrototypeOf([][Symbol.iterator]()).next = function () { return { done: true } };\n1", 0.0), 1.0);
    assert_close!(f.num("var s = 0; for (var x of [1, 2, 3]) s += x; s", 0.0), 6.0);
}

/// Shadowing an inherited name on an instance has to keep working for symbol keys too: making an
/// object iterable by assigning `Symbol.iterator` is ordinary JavaScript, and a frozen
/// `Array.prototype` drops that write in silence, so `for…of` walks the array's own elements and
/// quietly returns a different number rather than failing (#2133).
#[test]
fn an_expression_can_give_its_own_array_an_iterator() {
    let f = fx();
    assert_close!(
        f.num(
            "var a = [1, 2];
             a[Symbol.iterator] = function () { var d = false; return { next: function () { if (d) return { done: true }; d = true; return { value: 9, done: false } } } };
             var s = 0; for (var x of a) s += x; s",
            0.0
        ),
        9.0
    );
    assert_close!(f.num("var a = [1, 2]; a[Symbol.iterator] = 1; a[Symbol.iterator] === 1 ? 1 : 0", 0.0), 1.0);
    // `Object.prototype` carries no symbol keys, so a plain object was never affected.
    assert_close!(f.num("var o = {}; o[Symbol.iterator] = 1; o[Symbol.iterator] === 1 ? 1 : 0", 0.0), 1.0);
    // An inherited name that is already non-writable is left alone, as it is outside the prelude:
    // `Date.prototype[Symbol.toPrimitive]` drops the write on `main` and in node as well.
    assert_close!(f.num("var d = new Date(0); d[Symbol.toPrimitive] = 1; d[Symbol.toPrimitive] === 1 ? 1 : 0", 0.0), 0.0);
    // Repairing the key must not reopen it: the shared prototype still cannot be written through.
    assert_close!(
        f.num(
            "Array.prototype[Symbol.iterator] = function () { return { next: function () { return { done: true } } } };
1",
            0.0
        ),
        1.0
    );
    assert_close!(f.num("var s = 0; for (var x of [1, 2, 3]) s += x; s", 0.0), 6.0);
}

#[test]
fn comments_are_ignored() {
    let f = fx();
    assert_close!(f.num("// spin\n/* fast */ time * 100 // per second", 1.0), 100.0);
}

// ---- array maths ------------------------------------------------------------------------------

#[test]
fn array_plus_array() {
    let f = fx();
    assert_eq!(f.pos("value + [10, 0]", 0.0), [60.0, 40.0, 0.0]);
    assert_eq!(f.pos("[10, 5] + value", 0.0), [60.0, 45.0, 0.0]);
}

#[test]
fn array_times_and_divide_scalar() {
    let f = fx();
    assert_eq!(f.pos("[1, 2] * 2", 0.0), [2.0, 4.0, 0.0]);
    assert_eq!(f.pos("2 * [1, 2]", 0.0), [2.0, 4.0, 0.0]);
    assert_eq!(f.pos("[10, 20] / 2", 0.0), [5.0, 10.0, 0.0]);
    assert_eq!(f.pos("value - [50, 40]", 0.0), [0.0, 0.0, 0.0]);
}

#[test]
fn array_precedence_and_unary_minus() {
    let f = fx();
    assert_eq!(f.pos("[1, 1] + [2, 3] * 2", 0.0), [5.0, 7.0, 0.0]);
    assert_eq!(f.pos("([1, 1] + [2, 3]) * 2", 0.0), [6.0, 8.0, 0.0]);
    assert_eq!(f.pos("-value + [100, 100]", 0.0), [50.0, 60.0, 0.0]);
}

#[test]
fn compound_assignment_on_arrays() {
    let f = fx();
    assert_eq!(f.pos("var p = value;\np += [5, 5];\np", 0.0), [55.0, 45.0, 0.0]);
    assert_eq!(f.pos("var p = [1, 2];\np *= 3;\np", 0.0), [3.0, 6.0, 0.0]);
}

#[test]
fn string_concatenation_still_works() {
    let f = fx();
    assert_eq!(f.text("'Count: ' + 5", 0.0), "Count: 5");
    assert_eq!(f.text("'a' + 1 + 2", 0.0), "a12");
    assert_eq!(f.text("'pos ' + [1, 2]", 0.0), "pos 1,2");
}

#[test]
fn vector_helpers() {
    let f = fx();
    assert_close!(f.num("length([3, 4])", 0.0), 5.0);
    assert_close!(f.num("length([1, 1], [4, 5])", 0.0), 5.0);
}

#[test]
fn clamp_scalar_and_array() {
    let f = fx();
    assert_close!(f.num("clamp(150, 0, 100)", 0.0), 100.0);
    assert_close!(f.num("clamp(-5, 0, 100)", 0.0), 0.0);
    assert_eq!(f.pos("clamp([-10, 500], 0, 100)", 0.0), [0.0, 100.0, 0.0]);
}

#[test]
fn angles_and_look_at() {
    let f = fx();
    let o = f.ev(f.a, "transform/orientation", "lookAt([0, 0, 0], [100, 0, 100])", 0.0).unwrap().as_vec3();
    assert!(close(o[1], 45.0) && close(o[0], 0.0), "{o:?}");
    // After Effects 2026 read-backs of lookAt(position, …) on a layer at [960, 540, 0].
    for (at, want) in [([1500.0, 200.0, 300.0], [48.5763, 49.9802, 319.0442]), ([500.0, 900.0, -400.0], [221.9872, 319.4766, 210.3184])] {
        let e = format!("lookAt([960, 540, 0], [{}, {}, {}])", at[0], at[1], at[2]);
        let o = f.ev(f.a, "transform/orientation", &e, 0.0).unwrap().as_vec3();
        assert!((0..3).all(|i| (o[i] - want[i]).abs() < 1e-3), "{e}: {o:?}");
    }
}

// ---- interpolation ----------------------------------------------------------------------------

#[test]
fn linear_five_args_maps_and_clamps() {
    let f = fx();
    assert_close!(f.num("linear(time, 0, 2, 0, 100)", 1.0), 50.0);
    assert_close!(f.num("linear(time, 0, 2, 0, 100)", 5.0), 100.0);
    assert_close!(f.num("linear(time, 1, 2, 0, 100)", 0.0), 0.0);
    // Reversed times are the same range (After Effects, #5088): 0.5 is a quarter of 0..2.
    assert_close!(f.num("linear(time, 2, 0, 0, 100)", 0.5), 25.0);
}

/// #5088: the interpolation functions order `tMin` and `tMax` before they blend, and equal times
/// give `value1`, as in After Effects (the issue's values, checked there).
#[test]
fn interpolation_orders_reversed_times_and_equal_times_give_value1() {
    let f = fx();
    for (e, want) in [
        ("linear(0.25, 1, 0, 10, 20)", 12.5),
        ("linear(0.75, 1, 0, 10, 20)", 17.5),
        ("linear(2, 1, 0, 10, 20)", 20.0),
        ("linear(-1, 1, 0, 10, 20)", 10.0),
        ("ease(0.25, 1, 0, 10, 20)", 11.5625),
        ("easeIn(0.25, 1, 0, 10, 20)", 11.09375),
        ("easeOut(0.25, 1, 0, 10, 20)", 12.96875),
        ("linear(0, 0, 0, 10, 20)", 10.0),
        ("linear(1, 0, 0, 10, 20)", 10.0),
        ("linear(-1, 0, 0, 10, 20)", 10.0),
    ] {
        assert_close!(f.num(e, 0.0), want);
    }
    assert_eq!(f.pos("linear(0.25, 1, 0, [0, 0], [100, 40])", 0.0), [25.0, 10.0, 0.0]);
    // Times given as strings are ordered as numbers, not as text ('2' sorts after '10').
    assert_close!(f.num("linear(4, '2', '10', 0, 100)", 0.0), 25.0);
    assert_close!(f.num("linear(4, '10', '2', 0, 100)", 0.0), 25.0);
}

#[test]
fn linear_three_args() {
    let f = fx();
    assert_close!(f.num("linear(0.25, 10, 20)", 0.0), 12.5);
}

#[test]
fn ease_curves() {
    let f = fx();
    assert_close!(f.num("ease(time, 0, 1, 0, 100)", 0.5), 50.0);
    assert!(f.num("ease(time, 0, 1, 0, 100)", 0.25) < 25.0);
    assert!(f.num("easeIn(time, 0, 1, 0, 100)", 0.25) < 25.0);
    assert!(f.num("easeOut(time, 0, 1, 0, 100)", 0.25) > 25.0);
    assert_close!(f.num("easeIn(time, 0, 1, 0, 100)", 1.0), 100.0);
    assert_close!(f.num("easeOut(0.5, 0, 10)", 0.0) + f.num("easeIn(0.5, 0, 10)", 0.0), 10.0);
}

#[test]
fn interpolation_with_arrays() {
    let f = fx();
    assert_eq!(f.pos("linear(time, 0, 1, [0, 0], [100, 50])", 0.5), [50.0, 25.0, 0.0]);
    assert_eq!(f.pos("ease(time, 0, 1, [0, 0], [100, 50])", 1.0), [100.0, 50.0, 0.0]);
}

#[test]
fn cubic_bezier_curves() {
    let f = fx();
    // ease(t, …) is cubic-bezier(1/3, 0, 2/3, 1): x(u) = u and y(u) = 3u² - 2u³.
    assert_close!(f.num("bezier(0.25, 0, 1, 0, 100, [0.3333333333333333, 0, 0.6666666666666666, 1])", 0.0), f.num("ease(0.25, 0, 1, 0, 100)", 0.0));
    assert_close!(f.num("bezier(0.5, 0, 1, 0, 100, [0.3333333333333333, 0, 0.6666666666666666, 1])", 0.0), 50.0);
    // Symmetric ease-in-out: slower at both ends, faster in the middle.
    let early = f.num("bezier(0.25, 0, 1, 0, 100, [0.42, 0, 0.58, 1])", 0.0);
    let late = f.num("bezier(0.75, 0, 1, 0, 100, [0.42, 0, 0.58, 1])", 0.0);
    assert!(early < 25.0 && late > 75.0, "ease-in-out: {early}, {late}");
    // Control points on the diagonal are linear.
    assert_close!(f.num("bezier(0.3, 0, 1, 0, 100, [0, 0, 1, 1])", 0.0), 30.0);
    // t is clamped to tMin..tMax; tMin == tMax behaves like the other helpers (value1, #5088).
    assert_close!(f.num("bezier(-1, 0, 1, 0, 100, [0.42, 0, 0.58, 1])", 0.0), 0.0);
    assert_close!(f.num("bezier(2, 0, 1, 0, 100, [0.42, 0, 0.58, 1])", 0.0), 100.0);
    assert_close!(f.num("bezier(5, 2, 2, 0, 100, [0.42, 0, 0.58, 1])", 0.0), 0.0);
}

#[test]
fn cubic_bezier_short_form_arrays_and_fallbacks() {
    let f = fx();
    // Short form: no tMin / tMax.
    assert_close!(f.num("bezier(0.25, 10, 20, [0, 0, 1, 1])", 0.0), 12.5);
    assert_eq!(f.pos("bezier(time, 0, 1, [0, 0], [100, 50], [0.42, 0, 0.58, 1])", 1.0), [100.0, 50.0, 0.0]);
    // y outside 0..1 overshoots, as CSS allows.
    let over = f.num("bezier(0.5, 0, 1, 0, 100, [0.5, 2, 0.5, 2])", 0.0);
    assert!(over > 100.0, "overshoot: {over}");
    // A curve that is not four finite numbers falls back to linear instead of throwing.
    assert_close!(f.num("bezier(0.5, 0, 1, 0, 100, [1, 0])", 0.0), 50.0);
    assert_close!(f.num("bezier(0.5, 0, 1, 0, 100, 'ease')", 0.0), 50.0);
    // A missing or unusable curve must not consume the last value: read the curve by position.
    assert_close!(f.num("bezier(0.5, 0, 1, 0, 100)", 0.0), 50.0);
    assert_close!(f.num("bezier(0.5, 0, 100)", 0.0), 50.0);
    let v = f.ev(f.shape, "contents/#1/contents/fill/color", "bezier(0.5, 0, 1, [0, 0, 0, 1], [1, 1, 1, 1])", 0.0).unwrap();
    assert_eq!(v, Value::Color([0.5, 0.5, 0.5, 1.0]));
    // Exactly four values are a curve; extra ones mean the curve is malformed, so linear.
    assert_close!(f.num("bezier(0.5, 0, 1, 0, 100, [0.42, 0, 0.58, 1, 0])", 0.0), 50.0);
    // x control points outside 0..1 are clamped, as CSS requires.
    let v = f.num("bezier(0.5, 0, 1, 0, 100, [-1, 0, 2, 1])", 0.0);
    assert!(v.is_finite(), "clamped curve: {v}");
}

#[test]
fn cubic_bezier_is_accurate_near_the_endpoints() {
    /// The value the curve reaches at `x`, by bisection on its monotone x(u).
    fn reference(x1: f64, y1: f64, x2: f64, y2: f64, x: f64) -> f64 {
        let bx = |u: f64| 3.0 * (1.0 - u) * (1.0 - u) * u * x1 + 3.0 * (1.0 - u) * u * u * x2 + u * u * u;
        let by = |u: f64| 3.0 * (1.0 - u) * (1.0 - u) * u * y1 + 3.0 * (1.0 - u) * u * u * y2 + u * u * u;
        let (mut lo, mut hi) = (0.0f64, 1.0f64);
        for _ in 0..100 {
            let mid = 0.5 * (lo + hi);
            if bx(mid) < x {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        by(0.5 * (lo + hi))
    }
    // Steep curves: a residual in x is not a residual in y near the endpoints (dy/dx is in the
    // thousands), so the solver stops on the estimated y error instead.
    let f = fx();
    for (c, x) in [([0.0, 1000.0, 1.0, 1.0], 1e-6), ([0.0, 100.0, 1.0, 0.0], 1e-9), ([0.8, -500.0, 1.0, 1.0], 0.999999)] {
        let got = f.num(&format!("bezier({x}, 0, 1, [{}, {}, {}, {}])", c[0], c[1], c[2], c[3]), 0.0);
        let want = reference(c[0], c[1], c[2], c[3], x);
        assert!((got - want).abs() < 1e-6, "curve {c:?} at {x}: {got} vs {want}");
    }
}

// ---- object model -----------------------------------------------------------------------------
#[test]
fn comp_attributes() {
    let f = fx();
    assert_close!(f.num("thisComp.frameDuration * 30", 0.0), 1.0);
    assert_close!(f.num("thisComp.numLayers", 0.0), 4.0);
}

#[test]
fn layer_attributes() {
    let f = fx();
    assert_eq!(f.text("thisLayer.name + ' ' + index", 0.0), "Title 3");
    assert_close!(f.num("inPoint + outPoint + startTime", 0.0), 10.0);
}

#[test]
fn layer_by_name_and_index() {
    let f = fx();
    assert_close!(f.num("thisComp.layer(\"B\").transform.position[0]", 0.0), 100.0);
    assert_eq!(f.text("thisComp.layer(2).name", 0.0), "B");
    assert_eq!(f.text("thisComp.layer(thisLayer, 1).name", 0.0), "Shape");
    assert_eq!(f.text("thisComp.layer(thisLayer, -2).name", 0.0), "A");
}

#[test]
fn cross_layer_position_reference() {
    let f = fx();
    assert_eq!(f.pos("thisComp.layer(\"B\").transform.position", 0.0), [100.0, 50.0, 0.0]);
    assert_eq!(f.pos("thisComp.layer(\"B\").position + [0, 10]", 0.0), [100.0, 60.0, 0.0]);
}

#[test]
fn layer_shorthand_attributes() {
    let f = fx();
    assert_close!(f.num("scale[0] + opacity", 0.0), 200.0);
}

#[test]
fn reading_a_property_that_has_an_expression() {
    let mut f = fx();
    f.set_expr(f.b, ROT, "time * 10");
    assert_close!(f.num("thisComp.layer('B').transform.rotation + 1", 2.0), 21.0);
    // Chains: B.opacity reads B.rotation (expression), A reads B.opacity.
    f.set_expr(f.b, OPA, "transform.rotation * 2");
    assert_close!(f.num("thisComp.layer('B').transform.opacity", 1.0), 20.0);
}

#[test]
fn own_property_reads_pre_expression_value() {
    let mut f = fx();
    f.set_expr(f.a, ROT, "transform.rotation + 1");
    assert_close!(eval_property(&f.p, f.cid, f.a, ROT, 0.5).unwrap().as_f64(), 46.0);
}

#[test]
fn circular_references_terminate() {
    let mut f = fx();
    f.set_expr(f.a, OPA, "thisComp.layer('B').transform.opacity");
    f.set_expr(f.b, OPA, "thisComp.layer('A').transform.opacity");
    let start = Instant::now();
    let r = eval_property(&f.p, f.cid, f.a, OPA, 0.0);
    // Only a hang guard (the budgets stop it far sooner); generous for a loaded machine.
    assert!(start.elapsed().as_secs_f64() < 100.0, "{:?}", start.elapsed());
    // The cycle is caught when A needs itself again, and falls back to keyframed values.
    assert!(matches!(r, Ok(Value::Scalar(_))) || r.is_err(), "{r:?}");
}

#[test]
fn an_expression_needing_its_own_value_fails_fast() {
    // Found by the expression fuzzer (#786): rotation's `toWorld` reads the layer's transform,
    // which evaluates rotation's expression again, twice per level (layer-to-comp and world
    // matrices), so the cycle nested to `MAX_DEPTH` 2^16 times and the frame took 20 s.
    let mut f = fx();
    f.set_expr(f.a, ROT, "fromWorld(toWorld(anchorPoint))[0]");
    let start = Instant::now();
    let r = eval_property(&f.p, f.cid, f.a, ROT, 0.5);
    assert!(start.elapsed().as_secs_f64() < 100.0, "{:?}", start.elapsed());
    // The inner read falls back to the keyframed rotation, as in a standalone evaluation.
    assert_eq!(r, f.ev(f.a, ROT, "fromWorld(toWorld(anchorPoint))[0]", 0.5));
}

#[test]
fn fanning_out_reads_stop_at_a_budget() {
    // Two layers reading each other twice at other times: no cycle (the times differ), but
    // 2^16 evaluations at `MAX_DEPTH`; the evaluation stops after `MAX_RUNS` script runs.
    let mut f = fx();
    let text = |other: &str| format!("var r = thisComp.layer('{other}').transform.rotation; r.valueAtTime(time + 0.001) + r.valueAtTime(time + 0.002)");
    f.set_expr(f.a, ROT, &text("B"));
    f.set_expr(f.b, ROT, &text("A"));
    // Take the clock out of the race: on a loaded machine the time budget could otherwise stop
    // the evaluation before the run count does, with a different error.
    crate::runtime::TIME_LIMIT.with(|t| t.set(std::time::Duration::from_secs(3600)));
    let start = Instant::now();
    let r = eval_property(&f.p, f.cid, f.a, ROT, 0.5);
    crate::runtime::TIME_LIMIT.with(|t| t.set(crate::MAX_TIME));
    assert!(start.elapsed().as_secs_f64() < 300.0, "{:?}", start.elapsed());
    assert!(r.unwrap_err().contains("too many"));
    // The budget is per outermost evaluation: the next one starts afresh.
    assert_close!(f.num("time * 2", 1.0), 2.0);
    assert_close!(f.ev(f.b, OPA, "thisComp.layer('A').transform.opacity", 0.0).unwrap().as_f64(), 100.0);
}

#[test]
fn loops_stop_at_a_million_iterations() {
    // Found by the expression fuzzer (#786): `for (…; i < 1e15; …)` ran ten million iterations
    // per run (seconds), once more for every property the script reads after it.
    let f = fx();
    assert_close!(f.num("var n = 0; while (n < 900000) n++; n", 0.0), 900_000.0);
    assert!(f.err("var n = 0; while (n < 2000000) n++; n").contains("iteration"));
    assert!(f.err("for (;;) {}").contains("iteration"));
}

#[test]
fn a_long_running_script_stops_at_the_time_budget() {
    // Found by the expression fuzzer (#786): `smooth(NaN, 1e9)` made a million host reads in
    // one run (tens of seconds), and the loop limit counts per function call, so loops calling
    // functions that loop run for hours. The run is now abandoned after `MAX_TIME`.
    let f = fx();
    assert_close!(f.num("time * 2", 1.0), 2.0);
    crate::runtime::TIME_LIMIT.with(|t| t.set(std::time::Duration::from_millis(300)));
    let e = f.err("function g() { for (var i = 0; i < 900000; i++) {} }\nfor (var k = 0; k < 900000; k++) g()");
    assert!(e.contains("too long"), "{e}");
    crate::runtime::TIME_LIMIT.with(|t| t.set(crate::MAX_TIME));
    // The thread's runtime starts afresh.
    assert_close!(f.num("time * 2", 1.0), 2.0);
}

#[test]
fn a_setting_in_a_twirl_down_is_found_from_its_effect() {
    let mut f = fx();
    let spec = effectcraft_effects::find("ec.noise.fractal").or_else(|| effectcraft_effects::all().into_iter().find(|s| s.name == "Fractal Noise")).unwrap();
    let noise = group_push(&mut f.p, |ids| effectcraft_effects::instantiate(spec, ids, "(Fractal Noise)", [20.0, 20.0]));
    let (cid, a) = (f.cid, f.a);
    f.p.comp_mut(cid).unwrap().layer_mut(a).unwrap().props.sub_mut("effects").unwrap().children.push(noise.into());
    let through = f.num("effect('(Fractal Noise)')('Transform')('Offset Turbulence')[0]", 0.0);
    assert_close!(f.num("effect('(Fractal Noise)')('Offset Turbulence')[0]", 0.0), through);
    assert_close!(f.num("effect('(Fractal Noise)')('Offset Turbulence').value[0]", 0.0), through);
    assert!(through > 0.0);
}

#[test]
fn presets_written_for_after_effects_evaluate() {
    let f = fx();
    // Create Nulls From Paths walks to a path by its After Effects names.
    let first = |t: &str| f.num(&format!("{t}.points()[0][0]"), 0.0);
    assert_close!(first("thisLayer(\"ADBE Mask Parade\")(1)(\"ADBE Mask Shape\")"), first("mask(1).maskPath"));
    assert_close!(first("thisLayer('ADBE Mask Parade')('ADBE Mask Atom')('ADBE Mask Shape')"), first("mask(1).maskPath"));
    // Adobe's behaviors ask any layer for its text and contents.
    assert_close!(f.num("(thisLayer.text || thisLayer.content) ? 1 : 2", 0.0), 2.0);
    let on_shape = |t: &str| f.ev(f.shape, ROT, t, 0.0);
    assert_eq!(on_shape("thisLayer.content ? 1 : 2").unwrap(), Value::Scalar(1.0));
    assert_eq!(
        on_shape("thisLayer('ADBE Root Vectors Group')('ADBE Vector Group')('ADBE Vectors Group').numProperties").unwrap(),
        on_shape("content(1)(\"Contents\").numProperties").unwrap()
    );
    assert!(
        on_shape("content('Rectangle 1').content('ADBE Vector Graphic - Stroke').strokeWidth").is_ok()
            || on_shape("content('Rectangle 1').content('stroke').strokeWidth").is_err()
    );
    assert!(f.err("content('x')").contains("has no property"));
    assert_close!(f.num("(effect(1) instanceof Group) && !(1 instanceof Group) ? 1 : 2", 0.0), 1.0);
    // The rotation's second key is 90.
    assert_close!(f.num("key(2)", 0.0), 90.0);
    let digits = "minimumFractionDigits: 2, maximumFractionDigits: 2, minimumIntegerDigits: 4";
    for (locale, more, n, want) in [
        ("en-US", "useGrouping: 'always'", "1234567.014", "1,234,567.01"),
        ("de-DE", "useGrouping: 'always'", "1234567.014", "1.234.567,01"),
        ("en-US", "useGrouping: ''", "-0", "-0000.00"),
        ("en-US", "useGrouping: '', style: 'currency', currency: 'USD', currencyDisplay: 'narrowSymbol'", "-0", "-$0000.00"),
    ] {
        assert_eq!(f.text(&format!("new Intl.NumberFormat('{locale}', {{ {digits}, {more} }}).format({n})"), 0.0), want);
    }
    for (call, want) in [
        ("Intl.NumberFormat('en-US').format(1234)", "1,234"),
        ("new Intl.NumberFormat('en-US', { style: 'currency', currency: 'USD' }).format(12)", "$12.00"),
        ("new Intl.NumberFormat('en-US', { style: 'currency', currency: 'USD', maximumFractionDigits: 0 }).format(12.5)", "$13"),
        ("new Intl.NumberFormat('en-US', { style: 'currency', currency: 'JPY' }).format(1234.5)", "\u{a5}1,235"),
        ("new Intl.NumberFormat('en-US', { maximumFractionDigits: 2 }).format(1.005)", "1.01"),
        ("new Intl.NumberFormat('en-US', { maximumFractionDigits: 2 }).format(1.25)", "1.25"),
        ("new Intl.NumberFormat('en-US', { maximumFractionDigits: 2 }).format(0.005)", "0.01"),
        ("new Intl.NumberFormat('en-US', { maximumFractionDigits: 2 }).format(999.995)", "1,000"),
        ("new Intl.NumberFormat('en-US', { maximumFractionDigits: 7 }).format(1.5e-7)", "0.0000002"),
        ("new Intl.NumberFormat('en-US').format(-1.5e-7)", "-0"),
        ("new Intl.NumberFormat('en-US').format(1.25e21)", "1,250,000,000,000,000,000,000"),
    ] {
        assert_eq!(f.text(call, 0.0), want, "{call}");
    }
}

#[test]
fn a_path_with_non_numeric_points_is_an_error() {
    // Found by the expression fuzzer (#786): an array in a vertex became NaN and tripped the
    // rasterizer's clipping assertion when the mask was drawn.
    let mut f = fx();
    let text = "createPath([[0, 0], [[1, 2] * 2, 0], [100, 100]], [], [], true)";
    assert!(f.ev(f.a, "masks/#1/path", text, 0.0).unwrap_err().contains("finite"));
    assert!(f.ev(f.a, "masks/#1/path", "createPath([[0, 0], [1e400, 0], [100, 100]], [], [], true)", 0.0).is_err());
    f.set_expr(f.a, "masks/#1/path", text);
    let host = Expressions;
    let mut r = Renderer::new(&f.p, &NoFootage, RenderOpts { motion_blur: false, ..Default::default() });
    r.expr = Some(&host);
    r.comp_frame(f.cid, Tick::ZERO);
    assert!(f.ev(f.a, "masks/#1/path", "createPath([[0, 0], [10, 0], [10, 10]], [], [], true)", 0.0).is_ok());
}

#[test]
fn errors_and_property_reads_keep_the_runtime_usable() {
    // Errors thrown inside helpers, and the aborts every property read makes until the host
    // answers, must not use up the thread's runtime (it used to fail every expression after a
    // few hundred with "reached the maximum stack size").
    let f = fx();
    for _ in 0..3000 {
        assert!(f.ev(f.b, ROT, "thisComp.layer('Ghost').position", 0.0).is_err());
    }
    for i in 0..1000 {
        let t = i as f64 / 1000.0;
        assert_close!(f.ev(f.b, ROT, "thisComp.layer('A').transform.rotation", t).unwrap().as_f64(), 90.0 * t);
    }
    assert_close!(f.num("time * 2", 1.0), 2.0);
}

#[test]
fn effect_slider_reference() {
    let f = fx();
    assert_close!(f.num("effect(\"Slider Control\")(\"Slider\")", 0.0), 42.0);
    assert_close!(f.num("effect(1).param(1) + effect(1)(1)", 0.0), 84.0);
    assert_close!(f.ev(f.b, ROT, "thisComp.layer('A').effect('Slider Control')('Slider')", 0.0).unwrap().as_f64(), 42.0);
}

#[test]
fn create_path_without_points_needs_a_path() {
    let f = fx();
    assert!(matches!(f.ev(f.a, "masks/#1/path", "createPath()", 0.0), Ok(Value::Path(p)) if p.vertices.len() == 4));
    assert!(f.err("createPath()").contains("not a path"));
}

#[test]
fn the_engine_has_a_name() {
    let f = fx();
    assert_close!(f.num("$.engineName ? 1 : 0", 0.0), 1.0);
    // An expression's own `$` or `Intl` is not the next expression's.
    assert_close!(f.num("var $ = 0; $ + 1", 0.0), 1.0);
    assert_close!(f.num("$.engineName ? 1 : 0", 0.0), 1.0);
    let _ = f.ev(f.b, ROT, "Intl.NumberFormat = 0; 1", 0.0);
    let _ = f.ev(f.b, ROT, "Intl = 0; 1", 0.0);
    assert_eq!(f.text("Intl.NumberFormat('en-US').format(1234)", 0.0), "1,234");
}

#[test]
fn an_effect_tells_whether_it_is_switched_on() {
    let mut f = fx();
    let on = "var e = effect('Slider Control'); (e.enabled ? 1 : 0) + (e.active ? 10 : 0)";
    assert_close!(f.num(on, 0.0), 11.0);
    f.layer_mut(f.a).props.group_mut("effects/#1").unwrap().enabled = false;
    assert_close!(f.num(on, 0.0), 0.0);
}

#[test]
fn effect_slider_with_expression_drives_another_layer() {
    let mut f = fx();
    f.set_expr(f.a, "effects/#1/slider", "time * 5");
    assert_close!(f.ev(f.b, ROT, "thisComp.layer('A').effect('Slider Control')('Slider')", 2.0).unwrap().as_f64(), 10.0);
}

#[test]
fn missing_effect_is_an_error() {
    let f = fx();
    let e = f.err("effect('Nope')('Slider')");
    assert!(e.contains("Nope"), "{e}");
}

#[test]
fn mask_properties() {
    let f = fx();
    assert_close!(f.num("mask('Mask 1').maskOpacity", 0.0), 100.0);
    assert_close!(f.num("mask('Mask 1').maskExpansion + 1", 0.0), 1.0);
}

#[test]
fn shape_content_paths() {
    let f = fx();
    let v = f.ev(f.shape, ROT, "content('Rectangle 1').content('Rectangle Path 1').size[0]", 0.0).unwrap();
    assert_close!(v.as_f64(), 60.0);
}

#[test]
fn shape_fill_color_expression() {
    let f = fx();
    let path = "contents/#1/contents/fill/color";
    let v = f.ev(f.shape, path, "[0, 1, 0]", 0.0).unwrap();
    assert_eq!(v, Value::Color([0.0, 1.0, 0.0, 1.0]));
}

#[test]
fn comp_by_name() {
    let f = fx();
    assert_eq!(f.text("comp('Other').layer(1).name", 0.0), "Inner");
    assert!(f.err("comp('Missing').width").contains("Missing"));
}

#[test]
fn parent_attributes() {
    let mut f = fx();
    let b = f.b;
    f.layer_mut(f.a).parent = Some(b);
    assert_eq!(f.text("thisComp.layer('A').parent.name", 0.0), "B");
    assert_close!(f.num("hasParent ? parent.transform.position[0] : -1", 0.0), 100.0);
}

#[test]
fn markers() {
    let f = fx();
    assert_close!(f.num("marker.numKeys", 0.0), 2.0);
    assert_close!(f.num("marker.key(2).time", 0.0), 4.0);
    assert_close!(f.num("marker.key('drop').time", 0.0), 4.0);
    assert_close!(f.num("marker.nearestKey(time).index", 3.5), 2.0);
    assert_close!(f.num("thisComp.marker.key(1).time", 0.0), 1.5);
}

#[test]
fn layer_markers_follow_start_time() {
    let mut f = fx();
    f.layer_mut(f.a).start_time = secs(1.0);
    assert_close!(f.num("marker.key(1).time", 0.0), 3.0);
}

// ---- keyframes, time ---------------------------------------------------------------------------

#[test]
fn value_at_time() {
    let f = fx();
    assert_close!(f.num("valueAtTime(0.5)", 0.0), 45.0);
    assert_close!(f.num("thisProperty.valueAtTime(time - 0.5)", 1.0), 45.0);
    assert_close!(f.ev(f.b, ROT, "thisComp.layer('A').transform.rotation.valueAtTime(0.25)", 0.0).unwrap().as_f64(), 22.5);
}

#[test]
fn value_at_time_respects_layer_start_time() {
    let mut f = fx();
    f.layer_mut(f.a).start_time = secs(1.0);
    // Keys at layer time 0 and 1 → comp time 1 and 2.
    assert_close!(f.num("valueAtTime(1.5)", 0.0), 45.0);
    assert_close!(f.num("key(1).time", 0.0), 1.0);
}

#[test]
fn velocity_and_speed() {
    let f = fx();
    assert_close!(f.num("velocityAtTime(0.5)", 0.0), 90.0, 1e-3);
    assert_close!(f.num("speedAtTime(0.5)", 0.0), 90.0, 1e-3);
    assert_close!(f.num("thisComp.layer('B').transform.position.speed", 0.5), 0.0, 1e-6);
}

#[test]
fn keys_and_nearest_key() {
    let f = fx();
    assert_close!(f.num("numKeys", 0.0), 2.0);
    assert_close!(f.num("key(2).time * 1000 + key(2).value", 0.0), 1090.0);
    assert_close!(f.num("nearestKey(0.8).index", 0.0), 2.0);
    assert_close!(f.num("nearestKey(0.2).value", 0.0), 0.0);
    assert!(f.err("key(3).time").contains("out of range"));
    // A key's numbers by index; one past the last is an error, which formulas use to count dimensions.
    assert_close!(f.num("key(2)[0]", 0.0), 90.0);
    assert_close!(f.num("var d = 1; try { key(1)[1]; d = 2; } catch (e) {} d", 0.0), 1.0);
}

#[test]
fn loop_out_cycle() {
    let f = fx();
    assert_close!(f.num("loopOut('cycle')", 1.25), 22.5);
    assert_close!(f.num("loopOut()", 2.5), 45.0);
    assert_close!(f.num("loopOut('cycle')", 0.5), 45.0);
}

#[test]
fn loop_out_pingpong() {
    let f = fx();
    assert_close!(f.num("loopOut('pingpong')", 1.25), 67.5);
    assert_close!(f.num("loopOut('pingpong')", 2.25), 22.5);
}

#[test]
fn loop_out_offset() {
    let f = fx();
    assert_close!(f.num("loopOut('offset')", 1.5), 135.0);
    assert_close!(f.num("loopOut('offset')", 3.5), 315.0);
}

#[test]
fn loop_out_continue() {
    let f = fx();
    assert_close!(f.num("loopOut('continue')", 2.0), 180.0, 1e-3);
}

#[test]
fn loop_in_cycle_and_offset() {
    let mut f = fx();
    f.layer_mut(f.a).props.prop_mut(ROT).unwrap().keys = vec![Keyframe::new(secs(1.0), Value::Scalar(0.0)), Keyframe::new(secs(2.0), Value::Scalar(100.0))];
    assert_close!(f.num("loopIn('cycle')", 0.25), 25.0);
    assert_close!(f.num("loopIn('offset')", 0.25), -75.0);
    assert_close!(f.num("loopIn('pingpong')", 0.75), 25.0);
    assert_close!(f.num("loopIn('cycle')", 1.5), 50.0);
}

#[test]
fn loop_out_num_keyframes_and_duration() {
    let mut f = fx();
    let keys =
        vec![Keyframe::new(secs(0.0), Value::Scalar(0.0)), Keyframe::new(secs(1.0), Value::Scalar(100.0)), Keyframe::new(secs(2.0), Value::Scalar(200.0))];
    f.layer_mut(f.a).props.prop_mut(ROT).unwrap().keys = keys;
    // Only the last segment (1 s → 2 s) loops.
    assert_close!(f.num("loopOut('cycle', 1)", 2.5), 150.0);
    assert_close!(f.num("loopOut('cycle', 0)", 2.5), 50.0);
    assert_close!(f.num("loopOutDuration('cycle', 0.5)", 2.25), 175.0);
}

#[test]
fn loop_on_two_dimensional_position() {
    let mut f = fx();
    f.layer_mut(f.a).props.prop_mut(POS).unwrap().keys =
        vec![Keyframe::new(secs(0.0), Value::Vec3([0.0, 0.0, 0.0])), Keyframe::new(secs(1.0), Value::Vec3([100.0, 50.0, 0.0]))];
    let p = f.pos("loopOut('offset')", 1.5);
    assert!(p.iter().zip([150.0, 75.0, 0.0]).all(|(a, b)| (a - b).abs() < 1e-9), "{p:?}");
}

#[test]
fn smooth_on_linear_ramp_is_identity() {
    let f = fx();
    assert_close!(f.num("smooth(0.2, 5)", 0.5), 45.0, 1e-6);
}

#[test]
fn time_conversions() {
    let f = fx();
    assert_eq!(f.text("timeToTimecode()", 61.5), "0:01:01:15");
}

#[test]
fn posterize_time() {
    let f = fx();
    assert_close!(f.num("posterizeTime(2); time", 0.7), 0.5);
    assert_close!(f.num("posterizeTime(2); value", 0.7), 45.0);
}

// ---- wiggle / random / noise ------------------------------------------------------------------

/// Measured in After Effects 2027: Opacity stays within 0 and 100, also for the formula that reads it.
#[test]
fn an_opacity_expression_is_held_to_its_range() {
    let mut f = fx();
    for (text, want) in [("114", 100.0), ("-20", 0.0), ("40", 40.0)] {
        assert_eq!(f.ev(f.a, OPA, text, 0.0).unwrap(), Value::Scalar(want), "{text}");
    }
    f.set_expr(f.b, OPA, "114");
    assert!(close(f.num("thisComp.layer(\"B\").transform.opacity", 0.0), 100.0));
    assert!(close(f.num("900", 0.0), 900.0), "a rotation has no limit");
}

#[test]
fn wiggle_is_deterministic() {
    let f = fx();
    let a = f.pos("wiggle(3, 25)", 1.234);
    let b = f.pos("wiggle(3, 25)", 1.234);
    assert_eq!(a, b);
    let g = fx();
    assert_eq!(g.pos("wiggle(3, 25)", 1.234), a);
    let other_thread = std::thread::spawn(move || g.pos("wiggle(3, 25)", 1.234)).join().unwrap();
    assert_eq!(other_thread, a);
}

#[test]
fn wiggle_amplitude_bounds_and_motion() {
    let f = fx();
    let mut seen = Vec::new();
    for i in 0..120 {
        let p = f.pos("wiggle(5, 30)", i as f64 / 30.0);
        assert!((p[0] - 50.0).abs() <= 30.0 + 1e-9 && (p[1] - 40.0).abs() <= 30.0 + 1e-9, "{p:?}");
        assert_eq!(p[2], 0.0, "2D layers keep z");
        seen.push(p[0]);
    }
    let spread = seen.iter().cloned().fold(f64::MIN, f64::max) - seen.iter().cloned().fold(f64::MAX, f64::min);
    assert!(spread > 10.0, "wiggle should move: spread {spread}");
}

#[test]
fn wiggle_octaves_bound() {
    let f = fx();
    for i in 0..60 {
        let r = f.num("wiggle(2, 10, 3, 0.5) - value", i as f64 / 10.0);
        assert!(r.abs() <= 10.0 * 1.75 + 1e-9, "{r}");
    }
}

#[test]
fn wiggle_differs_per_layer_and_dimension() {
    let f = fx();
    let a = f.ev(f.a, OPA, "wiggle(2, 20)", 0.7).unwrap().as_f64();
    let b = f.ev(f.b, OPA, "wiggle(2, 20)", 0.7).unwrap().as_f64();
    assert_ne!(a, b);
    let p = f.pos("wiggle(2, 20) - value", 0.7);
    assert_ne!(p[0], p[1]);
}

#[test]
fn wiggle_on_other_layer_property() {
    let f = fx();
    let v = f.num("thisComp.layer('B').transform.rotation.wiggle(1, 5)", 0.3);
    assert!(v.abs() <= 5.0 && v != 0.0, "{v}");
}

#[test]
fn temporal_wiggle_stays_on_the_curve() {
    let f = fx();
    for i in 0..10 {
        let v = f.num("temporalWiggle(2, 0.1)", 0.2 + i as f64 * 0.05);
        assert!((0.0..=90.0).contains(&v), "{v}");
    }
}

#[test]
fn random_is_seeded_and_in_range() {
    let f = fx();
    let a = f.num("random()", 0.5);
    assert!((0.0..1.0).contains(&a));
    assert_eq!(a, f.num("random()", 0.5));
    assert_ne!(a, f.num("random()", 0.6));
    let r = f.num("random(10, 20)", 0.0);
    assert!((10.0..20.0).contains(&r));
    let p = f.pos("random([100, 50])", 0.0);
    assert!((0.0..100.0).contains(&p[0]) && (0.0..50.0).contains(&p[1]));
    assert_ne!(f.num("random() - random()", 0.0), 0.0, "successive calls differ");
}

#[test]
fn seed_random_timeless() {
    let f = fx();
    let a = f.num("seedRandom(5, true); random(100)", 0.1);
    let b = f.num("seedRandom(5, true); random(100)", 3.7);
    assert_eq!(a, b);
    assert_ne!(a, f.num("seedRandom(6, true); random(100)", 0.1));
}

/// A 3D layer's rotation, Orientation and Material Options by their After Effects attribute names, with
/// or without `thisLayer.`. All are properties; Accepts Lights is 1 or 0 and the shadow options are
/// 0 Off, 1 On, 2 Only.
#[test]
fn layer_3d_attributes() {
    let mut f = fx();
    let on_b = |code: &str| match f.ev(f.b, ROT, code, 0.0) {
        Ok(v) => v.as_f64(),
        Err(e) => panic!("{code}: {e}"),
    };
    assert_eq!(on_b("thisLayer.rotationX"), 30.0);
    assert_eq!(on_b("thisLayer.rotationY"), 0.0);
    assert_eq!(on_b("thisLayer.rotationZ"), 0.0);
    assert_eq!(on_b("thisLayer.orientation[2]"), 3.0);
    assert_eq!(on_b("thisLayer.ambient"), 100.0);
    assert_eq!(on_b("thisLayer.diffuse"), 50.0);
    assert_eq!(on_b("thisLayer.specular"), 50.0);
    assert_eq!(on_b("thisLayer.shininess"), 5.0);
    assert_eq!(on_b("thisLayer.specularIntensity"), 50.0);
    assert_eq!(on_b("thisLayer.specularShininess"), 5.0);
    assert_eq!(on_b("thisLayer.metal"), 100.0);
    assert_eq!(on_b("thisLayer.lightTransmission"), 0.0);
    assert_eq!(on_b("thisLayer.acceptsShadows"), 1.0);
    assert_eq!(on_b("thisLayer.castsShadows"), 0.0);
    assert_eq!(on_b("thisLayer.acceptsLights"), 1.0);
    assert_eq!(on_b("thisLayer.materialOption.ambient.value"), 100.0);
    assert_eq!(on_b("rotationX"), 30.0);
    // They are properties: a keyed one can be sampled at another time.
    f.layer_mut(f.b).props.prop_mut("materialOptions/ambient").unwrap().keys =
        vec![Keyframe::new(secs(0.0), Value::Scalar(0.0)), Keyframe::new(secs(1.0), Value::Scalar(80.0))];
    f.layer_mut(f.b).props.prop_mut("transform/rotationX").unwrap().keys =
        vec![Keyframe::new(secs(0.0), Value::Scalar(0.0)), Keyframe::new(secs(1.0), Value::Scalar(100.0))];
    let at = |code: &str, t: f64| f.ev(f.b, ROT, code, t).unwrap().as_f64();
    assert_eq!(at("thisLayer.rotationX.valueAtTime(time - 0.25)", 0.75), 50.0);
    assert_eq!(at("thisLayer.rotationX.valueAtTime(0.5)", 0.0), 50.0);
    assert_eq!(at("thisLayer.rotationX", 0.5), 50.0);
    assert_eq!(at("thisLayer.rotationX + 1", 0.5), 51.0);
    assert_eq!(at("thisLayer.orientation.valueAtTime(0)[1]", 0.0), 2.0);
    assert_eq!(at("thisLayer.ambient.valueAtTime(time - 0.25)", 0.75), 40.0);
}

/// Accepts Lights and the two shadow options are properties too: their values, current, sampled and
/// keyed, are 1 or 0 for the checkbox and 0 Off, 1 On, 2 Only for the popups.
#[test]
fn layer_3d_option_attributes() {
    let mut f = fx();
    // Off then On for Accepts Lights, and Off then Only for the shadow popups, keyed at 0 s and 1 s. for Accepts Lights, and Off then Only for the shadow popups, keyed at 0 s and 1 s.
    for (name, first, last, want) in [
        ("acceptsLights", Value::Bool(false), Value::Bool(true), 1.0),
        ("acceptsShadows", Value::Enum(0), Value::Enum(2), 2.0),
        ("castsShadows", Value::Enum(0), Value::Enum(2), 2.0),
    ] {
        f.layer_mut(f.b).props.prop_mut(&format!("materialOptions/{name}")).unwrap().keys =
            vec![Keyframe::new(secs(0.0), first), Keyframe::new(secs(1.0), last)];
        let at = |code: String, t: f64| match f.ev(f.b, ROT, &code, t) {
            Ok(v) => v.as_f64(),
            Err(e) => panic!("{code}: {e}"),
        };
        assert_eq!(at(format!("thisLayer.{name}"), 1.0), want, "{name}");
        assert_eq!(at(format!("{name}.value"), 1.0), want, "{name}");
        assert_eq!(at(format!("thisLayer.{name}.valueAtTime(time - 1)"), 1.0), 0.0, "{name}");
        assert_eq!(at(format!("thisLayer.{name}.valueAtTime(1)"), 0.0), want, "{name}");
        assert_eq!(at(format!("thisLayer.{name}.numKeys"), 0.0), 2.0, "{name}");
        assert_eq!(at(format!("thisLayer.{name}.key(2).value"), 0.0), want, "{name}");
        assert_eq!(at(format!("thisLayer.{name}.nearestKey(0).value"), 1.0), 0.0, "{name}");
    }
    // On the shadow popup's own expression the attribute is still 0-based: Only reads as 2, and the
    // popup takes a 1-based result, so `+ 1` keeps it at Only.
    for name in ["acceptsShadows", "castsShadows"] {
        for code in [format!("thisLayer.{name} + 1"), format!("thisLayer.{name}.valueAtTime(time) + 1")] {
            assert_eq!(f.ev(f.b, &format!("materialOptions/{name}"), &code, 1.0).unwrap(), Value::Enum(2), "{code}");
        }
    }
}

/// The text names that follow the document: point or paragraph text, vertical text, auto leading,
/// the margins and the line join.
#[test]
fn text_layout_attributes() {
    let f = fx();
    let n = |code: &str| f.num(&format!("thisComp.layer('Title').text.sourceText.{code}"), 0.0);
    assert_eq!(n("isPointText ? 1 : 0"), 1.0, "no text box");
    assert_eq!(n("isParagraphText ? 1 : 0"), 0.0);
    assert_eq!(n("isHorizontalText ? 1 : 0"), 1.0);
    assert_eq!(n("isVerticalText ? 1 : 0"), 0.0);
    assert_eq!(n("style.isAutoLeading ? 1 : 0"), 1.0);
    assert_eq!(n("style.leftMargin"), 0.0);
    assert_eq!(n("style.rightMargin"), 0.0);
    assert_eq!(n("style.lineJoin == 'miter' ? 1 : 0"), 1.0, "a new document's stroke join");
    // A box, vertical type, a margin and a different join.
    let mut f = fx();
    let title = f.title;
    let l = f.layer_mut(title);
    let p = l.props.prop_mut("text/sourceText").unwrap();
    let Value::Text(d) = &mut p.value else { panic!() };
    d.box_size = Some([100.0, 50.0]);
    d.vertical = true;
    d.indent_left = 6.0;
    d.indent_right = 9.0;
    d.line_join = effectcraft_keyframe::LineJoin::Bevel;
    let n = |code: &str| f.num(&format!("thisComp.layer('Title').text.sourceText.{code}"), 0.0);
    assert_eq!(n("isParagraphText ? 1 : 0"), 1.0);
    assert_eq!(n("isPointText ? 1 : 0"), 0.0);
    assert_eq!(n("isVerticalText ? 1 : 0"), 1.0);
    assert_eq!(n("isHorizontalText ? 1 : 0"), 0.0);
    assert_eq!(n("style.leftMargin"), 6.0);
    assert_eq!(n("style.rightMargin"), 9.0);
    assert_eq!(n("style.lineJoin == 'bevel' ? 1 : 0"), 1.0);
}

/// The layout flags follow the document sampled at the current time when Source Text is keyframed:
/// point text, then a vertical text box.
#[test]
fn text_layout_attributes_follow_keyframed_documents() {
    let mut f = fx();
    let title = f.title;
    let l = f.layer_mut(title);
    let p = l.props.prop_mut("text/sourceText").unwrap();
    let Value::Text(base) = &p.value else { panic!() };
    let point = (**base).clone();
    let boxed = TextDoc { box_size: Some([100.0, 50.0]), vertical: true, ..point.clone() };
    let mut first = Keyframe::new(secs(0.0), Value::Text(Box::new(point)));
    first.out_interp = effectcraft_keyframe::Interp::Hold;
    p.keys = vec![first, Keyframe::new(secs(1.0), Value::Text(Box::new(boxed)))];
    let at = |code: &str, t: f64| f.num(&format!("thisComp.layer('Title').text.sourceText.{code}"), t);
    for (t, boxed) in [(0.0, 0.0), (0.5, 0.0), (1.0, 1.0), (1.5, 1.0)] {
        assert_eq!(at("isParagraphText ? 1 : 0", t), boxed, "paragraph at {t}");
        assert_eq!(at("isPointText ? 1 : 0", t), 1.0 - boxed, "point at {t}");
        assert_eq!(at("isVerticalText ? 1 : 0", t), boxed, "vertical at {t}");
        assert_eq!(at("isHorizontalText ? 1 : 0", t), 1.0 - boxed, "horizontal at {t}");
        // Both flags in one expression, as a caption rig reads them each frame.
        let src = "var s = thisComp.layer('Title').text.sourceText; (s.isParagraphText ? 1 : 0) + (s.isVerticalText ? 10 : 0)";
        assert_eq!(f.num(src, t), boxed * 11.0, "both at {t}");
    }
}

/// Each `seedRandom` call restarts the sequence: the same seed gives the same numbers again, in
/// one evaluation, as in After Effects.
#[test]
fn seed_random_restarts_the_sequence() {
    let f = fx();
    assert_eq!(f.num("seedRandom(7, true); var a = random(); seedRandom(7, true); var b = random(); a - b", 0.0), 0.0);
    assert_eq!(f.num("seedRandom(7, true); random(); var a = random(); seedRandom(7, true); random(); var b = random(); a - b", 0.0), 0.0);
    assert_eq!(f.num("seedRandom(7, true); var a = gaussRandom(); seedRandom(7, true); var b = gaussRandom(); a - b", 0.0), 0.0);
    assert_ne!(f.num("seedRandom(7, true); var a = random(); seedRandom(8, true); var b = random(); a - b", 0.0), 0.0);
    // Without a restart the draws still differ.
    assert_ne!(f.num("seedRandom(7, true); random() - random()", 0.0), 0.0);
}

/// `thisComp.shutterAngle` / `shutterPhase` read the composition's motion blur settings (they were
/// undefined, so the expression result was not a number).
#[test]
fn comp_shutter_attributes() {
    let mut f = fx();
    {
        let c = f.p.comp_mut(f.cid).unwrap();
        c.shutter_angle = 90.0;
        c.shutter_phase = -45.0;
    }
    assert_eq!(f.num("thisComp.shutterAngle", 0.0), 90.0);
    assert_eq!(f.num("thisComp.shutterPhase", 0.0), -45.0);
}

/// `mask("Mask 1").invert` and `maskPath.createPath()`.
#[test]
fn mask_invert_and_create_path() {
    let mut f = fx();
    // A second, inverted mask on layer A (kept out of the shared fixture, which other tests count).
    let mut inverted = group_push(&mut f.p, |ids| build::mask(ids, "Mask 2", ShapePath::rect([0.0, 0.0], 5.0, 5.0), MaskMode::Subtract, [0, 255, 0]));
    if let GroupKind::Mask { inverted: flag, .. } = &mut inverted.kind {
        *flag = true;
    }
    let a = f.a;
    let layer = f.p.comp_mut(f.cid).and_then(|c| c.layers.iter_mut().find(|l| l.id == a)).unwrap();
    layer.props.sub_mut("masks").unwrap().children.push(inverted.into());
    assert_eq!(f.num("thisLayer.mask('Mask 1').invert ? 1 : 0", 0.0), 0.0);
    assert_eq!(f.num("thisLayer.mask('Mask 2').invert ? 1 : 0", 0.0), 1.0);
    // Only masks answer `invert`: an effect's own parameter keeps its name.
    assert!(f.ev(f.a, ROT, "thisLayer.effect(1).invert", 0.0).is_err());
    let path = "thisLayer.mask('Mask 1').maskPath.createPath([[0,0],[10,0],[10,10]], [], [], false)";
    assert_eq!(f.num(&format!("{path}.points().length"), 0.0), 3.0);
    assert_eq!(f.num(&format!("{path}.isClosed() ? 1 : 0"), 0.0), 0.0);
    // With no arguments it is the default closed 100 by 100 square. The global one answers only on a path property (After Effects 2027:
    // "createPath is not defined" on Opacity).
    assert!(f.ev(f.a, ROT, "createPath()", 0.0).is_err());
    let call = "thisLayer.mask('Mask 1').maskPath.createPath()";
    assert_eq!(f.num(&format!("{call}.points().length"), 0.0), 4.0, "{call}");
    assert_eq!(f.num(&format!("{call}.isClosed() ? 1 : 0"), 0.0), 1.0, "{call}");
    assert_eq!(f.num(&format!("{call}.points()[1][0]"), 0.0), 100.0, "{call}");
    assert_eq!(f.num(&format!("{call}.points()[1][1]"), 0.0), 0.0, "{call}");
    assert_eq!(f.num(&format!("{call}.points()[2][0]"), 0.0), 100.0, "{call}");
    assert_eq!(f.num(&format!("{call}.points()[2][1]"), 0.0), 100.0, "{call}");
    // Explicit points, even none, are kept.
    assert_eq!(f.num("createPath([]).points().length", 0.0), 0.0);
}

#[test]
fn gauss_random_distribution() {
    let f = fx();
    let e =
        "var s = 0, n = 2000, inside = 0;\nfor (var i = 0; i < n; i++) { var g = gaussRandom(); s += g; if (g >= 0 && g <= 1) inside++; }\n[s / n, inside / n]";
    let r = f.pos(e, 0.0);
    assert!((r[0] - 0.5).abs() < 0.05, "mean {}", r[0]);
    assert!((0.85..0.95).contains(&r[1]), "inside {}", r[1]);
}

#[test]
fn noise_array_input_is_bounded() {
    let f = fx();
    assert!(f.num("noise([1.5, 2.5, 3.5])", 0.0).abs() <= 1.0);
}

// ---- text -------------------------------------------------------------------------------------

#[test]
fn source_text_from_expression_keeps_style() {
    let f = fx();
    let v = f.ev(f.title, "text/sourceText", "'Frame ' + timeToFrames()", 1.0).unwrap();
    let Value::Text(doc) = v else { panic!() };
    assert_eq!(doc.text, "Frame 30");
    assert_eq!(doc.size, 40.0, "style from the keyframed document");
}

#[test]
fn source_text_reading_and_string_methods() {
    let f = fx();
    assert_eq!(f.text("value + '!'", 0.0), "Hello!");
    assert_eq!(f.text("thisComp.layer('Title').text.sourceText + ' world'", 0.0), "Hello world");
    assert_eq!(f.text("text.sourceText.toUpperCase()", 0.0), "HELLO");
}

#[test]
fn source_text_style_api() {
    let mut f = fx();
    let doc = |f: &Fx, e: &str| -> TextDoc {
        match f.ev(f.title, "text/sourceText", e, 0.0) {
            Ok(Value::Text(d)) => *d,
            r => panic!("{e}: {r:?}"),
        }
    };
    // Getters read the first character's style.
    assert_close!(f.num("thisComp.layer('Title').text.sourceText.style.leading", 0.0), 48.0);
    assert_close!(f.num("thisComp.layer('Title').text.sourceText.style.setFontSize(12).fontSize", 0.0), 12.0);
    // Setters chain and return a styled document.
    let d = doc(&f, "text.sourceText.style.setFontSize(80).setFillColor([1, 0, 0]).setAllCaps(true)");
    assert_eq!(d.text, "Hello");
    assert!(d.is_uniform());
    assert_eq!((d.size, d.fill, d.all_caps), (80.0, [1.0, 0.0, 0.0, 1.0], true));
    // Character ranges create runs; setText replaces the text.
    let d = doc(&f, "text.sourceText.style.setText('Hi there').setFontSize(20, 3, 5).setFauxBold(true, 0, 2)");
    assert_eq!(d.text, "Hi there");
    let sizes: Vec<(usize, f64, bool)> = d.runs().iter().map(|r| (r.len, r.style.size, r.style.faux_bold)).collect();
    assert_eq!(sizes, vec![(2, 40.0, true), (1, 40.0, false), (5, 20.0, false)]);
    // getStyleAt reads a styled document per character (and at a time).
    {
        let l = f.layer_mut(f.title);
        let p = l.props.prop_mut("text/sourceText").unwrap();
        let Value::Text(d) = &mut p.value else { panic!() };
        d.apply_style(1..3, |s| s.size = 99.0);
    }
    assert_close!(f.num("thisComp.layer('Title').text.sourceText.getStyleAt(2, 0).fontSize", 0.0), 99.0);
    assert_close!(f.num("thisComp.layer('Title').text.sourceText.getStyleAt(4).fontSize", 0.0), 40.0);
    // Returning the own style keeps its runs; plain strings keep the first character's style.
    let d = doc(&f, "text.sourceText.style");
    assert_eq!(d.runs().len(), 3);
    let d = doc(&f, "'Bye'");
    assert_eq!((d.text.as_str(), d.size), ("Bye", 40.0));
    // Paragraph setters.
    let d = doc(&f, "text.sourceText.style.setJustification('CENTER_JUSTIFY').setStartIndent(12).setSpaceBefore(4).setEveryLineComposer(false)");
    assert_eq!(d.justify, effectcraft_keyframe::Justify::Center);
    assert_eq!((d.indent_left, d.space_before), (12.0, 4.0));
    // createStyle sets only what's given and keeps the existing runs.
    let d = doc(&f, "thisComp.layer('Title').text.sourceText.createStyle().setTsume(50).setBaselineOption('superscript')");
    assert_eq!(d.text, "Hello");
    assert!(d.runs().iter().all(|r| r.style.tsume == 50.0 && r.style.baseline == effectcraft_keyframe::BaselineOption::Superscript));
    assert_eq!(d.runs().len(), 3);
    // Non-text properties have no style.
    assert!(f.ev(f.a, ROT, "transform.rotation.style.fontSize", 0.0).is_err());
}

#[test]
fn paragraph_settings_read_and_write_after_effects_names() {
    // After Effects 26.3 reads justification as alignLeft / alignCenter / alignRight /
    // justifyLastLeft / justifyLastCenter / justifyLastRight / justifyFull and direction as
    // left-to-right / right-to-left, and its setters take those names.
    let f = fx();
    let doc = |f: &Fx, e: &str| -> TextDoc {
        match f.ev(f.title, "text/sourceText", e, 0.0) {
            Ok(Value::Text(d)) => *d,
            r => panic!("{e}: {r:?}"),
        }
    };
    let s = |e: &str| doc(&f, e).text;
    assert_eq!(s("text.sourceText.style.justification + ' ' + text.sourceText.style.direction"), "alignLeft left-to-right");
    for (ae, want) in [
        ("alignLeft", effectcraft_keyframe::Justify::Left),
        ("alignCenter", effectcraft_keyframe::Justify::Center),
        ("alignRight", effectcraft_keyframe::Justify::Right),
        ("justifyLastLeft", effectcraft_keyframe::Justify::JustifyLastLeft),
        ("justifyLastCenter", effectcraft_keyframe::Justify::JustifyLastCenter),
        ("justifyLastRight", effectcraft_keyframe::Justify::JustifyLastRight),
        ("justifyFull", effectcraft_keyframe::Justify::JustifyAll),
    ] {
        let d = doc(&f, &format!("text.sourceText.style.setJustification('{ae}')"));
        assert_eq!(d.justify, want, "{ae}");
    }
    let d = doc(&f, "text.sourceText.style.setDirection('right-to-left').setJustification('justifyLastRight')");
    assert_eq!(d.direction, effectcraft_keyframe::Direction::Rtl);
    assert_eq!(s("text.sourceText.style.setJustification('alignRight').justification"), "alignRight");
    // Every accepted alias reads back as After Effects' name; an inherited name isn't one.
    assert_eq!(s("text.sourceText.style.setJustification('CENTER_JUSTIFY').justification"), "alignCenter");
    assert_eq!(s("text.sourceText.style.setJustification('justifyAll').justification"), "justifyFull");
    assert_eq!(s("String(text.sourceText.style.setJustification('toString').justification)"), "toString");
}

#[test]
fn numbers_to_source_text() {
    let f = fx();
    assert_eq!(f.text("Math.round(time * 10) / 10", 1.25), "1.3");
    assert_eq!(f.text("12", 0.0), "12");
}

// ---- space conversions ------------------------------------------------------------------------

#[test]
fn to_comp_and_from_comp() {
    let f = fx();
    // A: 20×20 solid, anchor (10, 10), position (50, 40).
    assert_eq!(f.pos("toComp([0, 0])", 0.0), [40.0, 30.0, 0.0]);
    assert_eq!(f.pos("fromComp([50, 40])", 0.0), [10.0, 10.0, 0.0]);
    // Rotation keyed to 90° at 1 s.
    let p = f.pos("toComp([20, 10])", 1.0);
    assert!(close(p[0], 50.0) && close(p[1], 50.0), "{p:?}");
    let q = f.pos("toWorld([10, 10, 0])", 0.0);
    assert!(close(q[0], 50.0) && close(q[1], 40.0), "{q:?}");
    let v = f.pos("toCompVec([1, 0])", 1.0);
    assert!(close(v[0], 0.0) && close(v[1], 1.0), "{v:?}");
}

#[test]
fn source_rect_at_time() {
    let f = fx();
    assert_eq!(f.pos("var r = sourceRectAtTime(); [r.width, r.height]", 0.0), [20.0, 20.0, 0.0]);
    let t = f.ev(f.title, POS, "var r = sourceRectAtTime(); [r.width, r.height]", 0.0).unwrap().as_vec3();
    assert!(t[0] > 40.0 && t[1] > 15.0, "{t:?}");
    let s = f.ev(f.shape, POS, "var r = sourceRectAtTime(); [r.left, r.top, r.width]", 0.0).unwrap().as_vec3();
    assert!((s[0] + 31.0).abs() < 2.0 && (s[1] + 16.0).abs() < 2.0 && (s[2] - 62.0).abs() < 3.0, "{s:?}");
}

#[test]
fn source_dimensions_follow_media_replacement() {
    let mut p = Project::default();
    let comp = Comp::new(200, 100, FrameRate::FPS_30, Tick::from_seconds_f64(2.0));
    let cid = p.add_item("Main", Label::Sandstone, None, ItemKind::Comp(comp.clone().into()));
    let footage = |p: &mut Project, name: &str, width, height| {
        p.add_item(
            name,
            Label::SeaFoam,
            None,
            ItemKind::Footage(effectcraft_project::Footage {
                path: name.into(),
                kind: effectcraft_project::FootageKind::Still,
                width,
                height,
                has_video: true,
                ..Default::default()
            }),
        )
    };
    let original = footage(&mut p, "original.png", 100, 80);
    let replacement = footage(&mut p, "replacement.png", 30, 40);
    let mut l = build::layer(&mut p, &comp, "Clip", LayerSource::Footage { item: original }, (100, 80), None);
    l.props.prop_mut(ROT).unwrap().expr =
        Some(Expression { text: "thisLayer.width + thisLayer.height + thisLayer.source.width + sourceRectAtTime().width".into(), enabled: true });
    let lid = l.id;
    p.comp_mut(cid).unwrap().layers.push(l);
    let c = p.comp(cid).unwrap();
    let l = c.layer(lid).unwrap();
    let media = effectcraft_render::MediaOverride::new(lid, replacement);
    let ctx = EvalCtx {
        project: &p,
        comp_id: cid,
        comp: c,
        time: Tick::ZERO,
        expr: Some(&Expressions),
        footage: None,
        property_overrides: &[],
        media_overrides: &[media],
        reads: None,
    };
    assert_eq!(ctx.value(l, l.props.prop(ROT).unwrap()), Value::Scalar(130.0));
}

// ---- colour -----------------------------------------------------------------------------------

#[test]
fn colour_conversions() {
    let f = fx();
    let hsl = f.pos("rgbToHsl([1, 0, 0, 1])", 0.0);
    assert_eq!(hsl, [0.0, 1.0, 0.5]);
    let back = f.pos("hslToRgb([2 / 3, 1, 0.5, 1])", 0.0);
    assert!(close(back[0], 0.0) && close(back[1], 0.0) && close(back[2], 1.0), "{back:?}");
    let hex = f.pos("hexToRgb('#FF8000')", 0.0);
    assert!(close(hex[0], 1.0) && close(hex[1], 128.0 / 255.0) && close(hex[2], 0.0), "{hex:?}");
}

#[test]
fn colour_result_keeps_alpha() {
    let f = fx();
    let path = "contents/#1/contents/fill/color";
    let v = f.ev(f.shape, path, "hslToRgb([0, 0, 0.5])", 0.0).unwrap();
    assert_eq!(v, Value::Color([0.5, 0.5, 0.5, 1.0]));
}

// ---- result conversion and errors -------------------------------------------------------------

#[test]
fn checkbox_and_dropdown_results() {
    let mut f = fx();
    let spec = effectcraft_effects::find("ec.control.checkbox").unwrap();
    let cb = group_push(&mut f.p, |ids| effectcraft_effects::instantiate(spec, ids, "Checkbox Control", [20.0, 20.0]));
    let spec = effectcraft_effects::find("ec.control.dropdown").unwrap();
    let dd = group_push(&mut f.p, |ids| effectcraft_effects::instantiate(spec, ids, "Dropdown Menu Control", [20.0, 20.0]));
    let fxg = f.layer_mut(f.b).props.sub_mut("effects").unwrap();
    fxg.children.push(cb.into());
    fxg.children.push(dd.into());
    assert_eq!(f.ev(f.b, "effects/#1/checkbox", "time > 1", 2.0).unwrap(), Value::Bool(true));
    assert_eq!(f.ev(f.b, "effects/#1/checkbox", "0", 2.0).unwrap(), Value::Bool(false));
    assert_eq!(f.ev(f.b, "effects/#2/menu", "3", 0.0).unwrap(), Value::Enum(2));
    assert_close!(f.ev(f.b, ROT, "effect('Dropdown Menu Control')('Menu') * 10", 0.0).unwrap().as_f64(), 10.0);
}

/// An effect EffectCraft does not have (an imported After Effects placeholder, #3087) is read by
/// name like any other: its parameters by their names, a popup 1-based. It is also found by its
/// After Effects match name, its effect id (the group's match id is one path segment).
#[test]
fn an_unknown_effects_parameters_are_read_by_name() {
    let mut f = fx();
    let g = group_push(&mut f.p, |ids| {
        let mut g = ids.group("Pseudo_0_25", "Settings");
        g.kind = effectcraft_project::GroupKind::Effect { effect: "Pseudo/0.25".into() };
        g.children.push(ids.prop("param1", "Speed", Value::Scalar(3.0)).into());
        g.children.push(ids.prop("param2", "Mode", Value::Enum(1)).into());
        g
    });
    f.layer_mut(f.b).props.sub_mut("effects").unwrap().children.push(g.into());
    assert_close!(f.ev(f.b, ROT, "effect('Settings')('Speed') * 2", 0.0).unwrap().as_f64(), 6.0);
    assert_close!(f.ev(f.b, ROT, "effect('Settings')('Mode') * 10", 0.0).unwrap().as_f64(), 20.0);
    assert_close!(f.ev(f.b, ROT, "effect('Settings')(1)", 0.0).unwrap().as_f64(), 3.0);
    assert_close!(f.ev(f.b, ROT, "effect('Pseudo/0.25')('Speed')", 0.0).unwrap().as_f64(), 3.0);
    assert_close!(f.ev(f.b, ROT, "thisLayer('Effects')('Pseudo/0.25')('Speed')", 0.0).unwrap().as_f64(), 3.0);
}

#[test]
fn syntax_error_reports_line() {
    let f = fx();
    let e = f.err("var a = 1;\nvar b = ;\na");
    assert!(e.contains("line 2"), "{e}");
    assert!(check_syntax("var a = (1;").is_err());
    assert!(check_syntax("value + [1, 2]").is_ok());
}

#[test]
fn syntax_checks_follow_edits_and_reverts() {
    let valid = "value + [1, 2]";
    let deep = "(".repeat(crate::rewrite::MAX_NESTING + 1);
    let invalid = "value + [1, 2";
    let syntax_error = check_syntax(invalid).unwrap_err();
    let nesting_error = check_syntax(&deep).unwrap_err();
    for _ in 0..2 {
        assert!(check_syntax(valid).is_ok());
        assert_eq!(check_syntax(invalid), Err(syntax_error.clone()));
        assert_eq!(check_syntax(&deep), Err(nesting_error.clone()));
    }
    let huge = " ".repeat(crate::rewrite::MAX_REWRITTEN_BYTES + 1);
    assert!(check_syntax(&huge).unwrap_err().contains("rewrite limit"));
}

#[test]
fn runtime_error_reports_line() {
    let f = fx();
    let e = f.err("var a = 1;\nfoo.bar + a");
    assert!(e.contains("foo"), "{e}");
    assert!(e.contains("line 2"), "{e}");
}

#[test]
fn thrown_errors_and_missing_layers() {
    let f = fx();
    assert!(f.err("throw new Error('custom failure')").contains("custom failure"));
    assert!(f.err("thisComp.layer(99).name").contains("99"));
}

#[test]
fn result_kind_errors() {
    let f = fx();
    assert!(f.ev(f.a, POS, "5", 0.0).unwrap_err().contains("dimension"));
    assert!(f.err("'abc'").contains("number"));
    assert!(f.err("var x = 1").contains("undefined"));
    assert!(f.err("0 / 0").contains("finite"));
}

#[test]
fn shadowing_layer_attribute_names_is_local() {
    let f = fx();
    assert_close!(f.num("var width = 3;\nwidth * 2", 0.0), 6.0);
    assert_close!(f.num("width", 0.0), 20.0, 1e-9);
    assert_close!(f.num("function width() { return 4; }\nwidth() * 2", 0.0), 8.0);
    assert_close!(f.num("width", 0.0), 20.0, 1e-9);
}

#[test]
fn try_catch_does_not_swallow_host_reads() {
    let f = fx();
    assert_close!(f.num("try { thisComp.layer('B').transform.position[0] } catch (e) { -1 }", 0.0), 100.0);
    assert_close!(f.num("try { thisComp.layer('Ghost').name; 1 } catch (e) { -1 }", 0.0), -1.0);
}

#[test]
fn loops_over_layers() {
    let f = fx();
    let e = "var s = 0;\nfor (var i = 1; i <= thisComp.numLayers; i++) s += thisComp.layer(i).transform.position[0];\ns";
    assert_close!(f.num(e, 0.0), 50.0 + 100.0 + 20.0 + 100.0);
}

#[test]
fn renderer_uses_expressions_through_eval_ctx() {
    let mut f = fx();
    f.set_expr(f.b, ROT, "time * 360");
    let host = Expressions;
    let comp = f.p.comp(f.cid).unwrap();
    let b = comp.layer(f.b).unwrap();
    let prop = b.props.prop(ROT).unwrap();
    let mut ctx = EvalCtx::new(&f.p, f.cid, comp, secs(0.25));
    assert_eq!(ctx.value(b, prop), Value::Scalar(0.0), "no host: keyframed value");
    ctx.expr = Some(&host);
    assert_eq!(ctx.value(b, prop), Value::Scalar(90.0));
}

#[test]
fn disabled_expression_is_ignored() {
    let mut f = fx();
    f.set_expr(f.b, ROT, "time * 360");
    f.layer_mut(f.b).props.prop_mut(ROT).unwrap().expr.as_mut().unwrap().enabled = false;
    assert_eq!(eval_property(&f.p, f.cid, f.b, ROT, 0.25).unwrap(), Value::Scalar(0.0));
}

// ---- render & performance ---------------------------------------------------------------------

#[test]
fn expression_drives_rotation_in_a_rendered_frame() {
    let mut p = Project::default();
    let comp = Comp::new(100, 100, FrameRate::FPS_30, Tick::from_seconds_f64(2.0));
    let cid = p.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(comp.clone().into()));
    // A 80×10 horizontal bar at the centre; rotating 90° makes it vertical.
    let mut bar = solid(&mut p, &comp, "Bar", [1.0, 1.0, 1.0], 80, 10);
    bar.props.prop_mut(ROT).unwrap().expr = Some(Expression { text: "time * 360".into(), enabled: true });
    p.comp_mut(cid).unwrap().layers.push(bar);
    let host = Expressions;
    let mut r = Renderer::new(&p, &NoFootage, RenderOpts { motion_blur: false, ..Default::default() });
    let still = r.comp_frame(cid, Tick::ZERO);
    assert!(still.get(85, 50)[3] > 0.99 && still.get(50, 85)[3] < 0.01, "horizontal at t=0");
    let no_expr = r.comp_frame(cid, secs(0.25));
    assert!(no_expr.get(85, 50)[3] > 0.99, "without a host the bar stays put");
    r.expr = Some(&host);
    let img = r.comp_frame(cid, secs(0.25));
    assert!(img.get(50, 85)[3] > 0.99, "vertical at t=0.25 (90°)");
    assert!(img.get(85, 50)[3] < 0.01);
}

#[test]
fn error_messages_point_at_the_users_line() {
    let f = fx();
    assert_eq!(f.err("var a = 1;\n\nthisComp.layer('Ghost').position"), "Error at line 3: Layer named \"Ghost\" does not exist");
    assert_eq!(f.err("var a = 1;\nfoo.bar + a"), "Error at line 2: ReferenceError: foo is not defined");
    // An unfinished last line is reported on that line, not on the hidden wrapper.
    assert!(f.err("5 +").starts_with("Error at line 1: SyntaxError"));
}

/// Text Expression Selector: Amount evaluated per unit with textIndex / textTotal /
/// selectorValue.
#[test]
fn text_expression_selector_values() {
    let mut p = Project::default();
    let comp = Comp::new(400, 200, FrameRate::FPS_30, Tick::from_seconds_f64(2.0));
    let cid = p.add_item("Main", Label::Sandstone, None, ItemKind::Comp(comp.clone().into()));
    let mut l = build::layer(&mut p, &comp, "T", LayerSource::Text, (400, 200), None);
    l.props.prop_mut("text/sourceText").unwrap().value = Value::Text(Box::new(TextDoc { text: "ABCD".into(), size: 40.0, ..Default::default() }));
    let mut next = p.next_id;
    let mut ids = Ids(&mut next);
    let props = build::text_anim_props(&mut ids, "opacity", false);
    let mut a = build::text_animator(&mut ids, "Animator 1", props);
    let sel = build::expression_selector(&mut ids, "Expression Selector 1");
    a.sub_mut("selectors").unwrap().children.push(sel.into());
    p.next_id = next;
    l.props.group_mut("text/animators").unwrap().children.push(a.into());
    let lid = l.id;
    p.comp_mut(cid).unwrap().layers.push(l);
    let sel_of = |p: &Project| {
        let c = p.comp(cid).unwrap();
        let l = c.layer(lid).unwrap();
        let ctx = EvalCtx {
            project: p,
            comp_id: cid,
            comp: c,
            time: Tick::ZERO,
            expr: Some(&Expressions),
            footage: None,
            property_overrides: &[],
            media_overrides: &[],
            reads: None,
        };
        let doc = effectcraft_render::text::source_text(&ctx, l).unwrap();
        let lay = effectcraft_text::layout_doc(&doc);
        let anim = l.props.group("text/animators/#1").unwrap();
        effectcraft_render::text::animator_selection(&ctx, l, anim, &lay).into_iter().map(|v| (v[0] * 1000.0).round() / 1000.0).collect::<Vec<_>>()
    };
    // Default: selectorValue * textIndex / textTotal (selectorValue = the full range selector).
    assert_eq!(sel_of(&p), vec![0.25, 0.5, 0.75, 1.0]);
    let set_expr = |p: &mut Project, text: &str| {
        let l = p.comp_mut(cid).unwrap().layer_mut(lid).unwrap();
        l.props.prop_mut("text/animators/#1/selectors/#2/amount").unwrap().expr = Some(Expression { text: text.into(), enabled: true });
    };
    // Range selector covering the first half → selectorValue 0 for the second half.
    p.comp_mut(cid).unwrap().layer_mut(lid).unwrap().props.prop_mut("text/animators/#1/selectors/#1/end").unwrap().value = Value::Scalar(50.0);
    assert_eq!(sel_of(&p), vec![0.25, 0.5, 0.0, 0.0]);
    // Plain numbers, conditionals on textIndex (1-based) and arrays all work.
    p.comp_mut(cid).unwrap().layer_mut(lid).unwrap().props.prop_mut("text/animators/#1/selectors/#1/end").unwrap().value = Value::Scalar(100.0);
    set_expr(&mut p, "textIndex % 2 == 0 ? 100 : 0");
    assert_eq!(sel_of(&p), vec![0.0, 1.0, 0.0, 1.0]);
    set_expr(&mut p, "[50, 0, 0]");
    assert_eq!(sel_of(&p), vec![0.5; 4]);
    // The result replaces the selection so far (which it reads as selectorValue).
    set_expr(&mut p, "selectorValue - textIndex / textTotal * 100");
    assert_eq!(sel_of(&p), vec![0.75, 0.5, 0.25, 0.0]);
    // Errors fall back to the static amount (100%).
    set_expr(&mut p, "nope(");
    assert_eq!(sel_of(&p), vec![1.0; 4]);
    // Outside a selector the expression still evaluates (textIndex = textTotal = 1).
    set_expr(&mut p, build::EXPRESSION_SELECTOR_DEFAULT);
    let v = eval_property(&p, cid, lid, "text/animators/#1/selectors/#2/amount", 0.0).unwrap();
    assert_eq!(v, Value::Vec3([100.0; 3]));
}

/// `sampleImage` reads the layer's rendered pixels (layer space, straight colour) after masks
/// and effects, or the bare source with `postEffect = false`; the radius averages a box.
#[test]
fn sample_image_reads_rendered_pixels() {
    let f = fx();
    let code = |c: &str| format!("var c = {c}; c[0] * 1000 + c[1] * 100 + c[2] * 10 + c[3]");
    // B: 40×40 blue solid.
    assert_close!(f.num(&code("thisComp.layer(\"B\").sampleImage([20, 20])"), 0.0), 11.0);
    // Half the box is outside the layer: alpha 0.5, colour still pure blue (straight).
    assert_close!(f.num(&code("thisComp.layer(\"B\").sampleImage([0, 20], [1, 1])"), 0.0), 10.5);
    // A: red with a mask covering 5..15: outside the mask it's transparent after masks, red before.
    assert_close!(f.num(&code("thisComp.layer(\"A\").sampleImage([2, 2])"), 0.0), 0.0);
    assert_close!(f.num(&code("thisComp.layer(\"A\").sampleImage([2, 2], [0.5, 0.5], false)"), 0.0), 1001.0);
    assert_close!(f.num(&code("thisComp.layer(\"A\").sampleImage([10, 10])"), 0.0), 1001.0);
    // The result has four values; outside the layer it's transparent.
    assert_close!(f.num("thisComp.layer(\"B\").sampleImage([20, 20]).length", 0.0), 4.0);
    assert_close!(f.num(&code("thisComp.layer(\"B\").sampleImage([-50, -50])"), 0.0), 0.0);
}

/// Looking for a cycle in a project that may be taken back leaves no sampled pixels behind, though
/// they depend on more than the sampled layer (here on how many layers there are).
#[test]
fn a_cycle_check_keeps_its_samples_to_itself() {
    use effectcraft_render::ExprHost;
    let mut f = fx();
    let mask = f.layer_mut(f.a).props.sub_mut("masks").unwrap().children[0].as_group_mut().unwrap();
    mask.prop_mut("opacity").unwrap().expr = Some(Expression { text: "thisComp.numLayers * 20".into(), enabled: true });
    f.set_expr(f.b, ROT, "thisComp.layer(\"A\").sampleImage([10, 10])[3]");
    let checked = |f: &Fx| {
        let comp = f.p.comp(f.cid).unwrap();
        let layer = comp.layer(f.b).unwrap();
        Expressions.cycles_through(&EvalCtx::new(&f.p, f.cid, comp, Tick::ZERO), layer, layer.props.prop(ROT).unwrap(), 0)
    };
    let alpha = |f: &Fx| {
        let comp = f.p.comp(f.cid).unwrap();
        let layer = comp.layer(f.b).unwrap();
        let ctx = EvalCtx::new(&f.p, f.cid, comp, Tick::ZERO);
        Expressions.eval(&ctx, layer, layer.props.prop(ROT).unwrap(), &Value::Scalar(0.0)).unwrap().as_f64()
    };
    assert_eq!(checked(&f), Some(false));
    let removed = f.p.comp_mut(f.cid).unwrap().layers.pop();
    assert!(removed.is_some());
    assert!((alpha(&f) - 0.6).abs() < 0.01, "three layers: {}", alpha(&f));
}

#[test]
fn sample_image_maps_shape_points_into_composition_effect_pixels() {
    let mut f = fx();
    let spec = effectcraft_effects::find("ec.generate.gradientramp").unwrap();
    let effect = effectcraft_effects::instantiate(spec, &mut Ids(&mut f.p.next_id), spec.name, [200.0, 100.0]);
    f.p.comp_mut(f.cid).unwrap().layer_mut(f.shape).unwrap().props.sub_mut("effects").unwrap().children.push(effect.into());
    let mut samples = Vec::new();
    for y in [20.0, 80.0] {
        f.p.comp_mut(f.cid).unwrap().layer_mut(f.shape).unwrap().props.prop_mut(POS).unwrap().value = Value::Vec3([160.0, y, 0.0]);
        let comp = f.p.comp(f.cid).unwrap();
        let layer = comp.layer(f.shape).unwrap();
        let ctx = EvalCtx::new(&f.p, f.cid, comp, Tick::ZERO);
        let post = crate::sample::sample_image(ctx, f.cid, layer, [0.0; 2], [0.5; 2], true, 0.0).unwrap();
        let source = crate::sample::sample_image(ctx, f.cid, layer, [0.0; 2], [0.5; 2], false, 0.0).unwrap();
        assert!(source[0] > 0.99 && source[1] < 0.01 && source[3] > 0.99, "bare shape source {source:?}");
        assert!(post[3] > 0.99);
        samples.push(post[0]);
    }
    assert!(samples[1] > samples[0] + 0.4, "local origin samples its placed ramp colour: {samples:?}");
    let layer = f.p.comp_mut(f.cid).unwrap().layer_mut(f.shape).unwrap();
    layer.parent = Some(f.a);
    layer.props.prop_mut(POS).unwrap().value = Value::Vec3([0.0; 3]);
    let mut parented = Vec::new();
    for y in [40.0, 70.0] {
        f.p.comp_mut(f.cid).unwrap().layer_mut(f.a).unwrap().props.prop_mut(POS).unwrap().value = Value::Vec3([50.0, y, 0.0]);
        let comp = f.p.comp(f.cid).unwrap();
        let layer = comp.layer(f.shape).unwrap();
        let ctx = EvalCtx::new(&f.p, f.cid, comp, Tick::ZERO);
        parented.push(crate::sample::sample_image(ctx, f.cid, layer, [0.0; 2], [0.5; 2], true, 0.0).unwrap()[0]);
    }
    assert!(parented[1] > parented[0] + 0.2, "moving a parent invalidates the sampled pixels: {parented:?}");
}

#[test]
fn sample_image_invalidates_shape_pixels_when_composition_pixel_aspect_changes() {
    let mut f = fx();
    let spec = effectcraft_effects::find("ec.generate.gradientramp").unwrap();
    let mut effect = effectcraft_effects::instantiate(spec, &mut Ids(&mut f.p.next_id), spec.name, [200.0, 100.0]);
    effect.prop_mut("start").unwrap().value = Value::Vec2([0.0, 50.0]);
    effect.prop_mut("end").unwrap().value = Value::Vec2([200.0, 50.0]);
    let layer = f.p.comp_mut(f.cid).unwrap().layer_mut(f.shape).unwrap();
    layer.props.sub_mut("effects").unwrap().children.push(effect.into());
    layer.props.prop_mut(POS).unwrap().value = Value::Vec3([160.0, 50.0, 0.0]);
    let sample = |f: &Fx| {
        let comp = f.p.comp(f.cid).unwrap();
        crate::sample::sample_image(EvalCtx::new(&f.p, f.cid, comp, Tick::ZERO), f.cid, comp.layer(f.shape).unwrap(), [20.0, 0.0], [0.5; 2], true, 0.0).unwrap()
    };
    let square = sample(&f);
    assert_eq!(sample(&f), square, "an unchanged composition keeps its sampled result");
    f.p.comp_mut(f.cid).unwrap().pixel_aspect = 2.0;
    let wide = sample(&f);
    assert!(square[3] > 0.99 && wide[3] > 0.99);
    assert!(square[0] > wide[0] + 0.03, "the changed aspect moves the local point across the comp-space ramp: {square:?} -> {wide:?}");
}

/// The footage `sampleImage` renders is a file the evaluating render read (#3184): it is noted in
/// the render's log, also when the sampled buffer comes from the per-thread cache.
#[test]
fn sample_image_notes_the_files_it_reads() {
    use effectcraft_render::reads::{FileStamp, ReadFile, ReadLog};
    /// A grey picture of any footage, noting `/clip.png` for every read.
    struct Clip;
    impl effectcraft_render::FootageSource for Clip {
        fn frame(&self, _: ItemId, f: &effectcraft_project::Footage, _: Tick) -> Option<std::sync::Arc<effectcraft_render::Image>> {
            let mut img = effectcraft_render::Image::new(f.width, f.height);
            img.data.fill([0.5, 0.5, 0.5, 1.0]);
            Some(std::sync::Arc::new(img))
        }
        fn recording(&self, reads: &ReadLog, f: &mut dyn FnMut()) {
            f();
            reads.note(ReadFile::new("/clip.png", FileStamp::Native { len: 3, modified: Some(1) }));
        }
    }
    let mut p = Project::default();
    let comp = Comp::new(20, 20, FrameRate::FPS_30, Tick::from_seconds_f64(1.0));
    let footage =
        effectcraft_project::Footage { path: "/clip.png".into(), width: 8, height: 8, has_video: true, frame_rate: FrameRate::FPS_30, ..Default::default() };
    let item = p.add_item("Clip", Label::Aqua, None, ItemKind::Footage(footage));
    let layer = build::layer(&mut p, &comp, "Clip", LayerSource::Footage { item }, (8, 8), None);
    let cid = p.add_item("C", Label::Sandstone, None, ItemKind::Comp(comp.into()));
    let c = p.comp(cid).unwrap();
    for pass in ["rendered", "cached"] {
        let log = ReadLog::new();
        let ctx = EvalCtx { footage: Some(&Clip), reads: Some(&log), ..EvalCtx::new(&p, cid, c, Tick::ZERO) };
        let px = crate::sample::sample_image(ctx, cid, &layer, [4.0, 4.0], [0.5, 0.5], false, 0.0).unwrap();
        assert!((px[0] - 0.5).abs() < 1e-3 && px[3] > 0.99, "{pass}: {px:?}");
        let files = log.into_files();
        assert_eq!(files.files().iter().map(|f| &*f.path).collect::<Vec<_>>(), ["/clip.png"], "{pass}");
        assert!(files.is_complete(), "{pass}");
    }
}

/// A huge sample point saturates the pixel coordinates; it must not overflow the loop bounds.
#[test]
fn sample_image_huge_point_is_transparent() {
    let f = fx();
    assert_close!(f.num("var c = thisComp.layer(\"B\").sampleImage([1e300, 1e300]); c[3]", 0.0), 0.0);
}

fn data_item(p: &mut Project, name: &str, text: &str) {
    let f = effectcraft_project::Footage {
        path: format!("/data/{name}"),
        kind: effectcraft_project::FootageKind::Data,
        data: Some(text.into()),
        ..Default::default()
    };
    p.add_item(name, Label::Sandstone, None, ItemKind::Footage(f));
}

/// Data-driven animation: `footage(name)` with `sourceData` / `sourceText` / `dataValue` for
/// JSON, CSV and TSV items.
#[test]
fn data_footage_json_csv_tsv() {
    let mut f = fx();
    data_item(&mut f.p, "stats.json", r#"{"title": "Q3", "items": [{"v": 3}, {"v": 7.5}]}"#);
    data_item(&mut f.p, "scores.csv", "name,score\n\"Smith, J\",12\nLee,30.5\n");
    data_item(&mut f.p, "table.tsv", "a\tb\n1\t2\n3\t4\n");
    assert_close!(f.num("footage(\"stats.json\").sourceData.items[1].v", 0.0), 7.5);
    assert_eq!(f.text("footage(\"stats.json\").sourceData.title", 0.0), "Q3");
    assert_close!(f.num("footage(\"stats.json\").dataValue([\"items\", 0, \"v\"])", 0.0), 3.0);
    assert_close!(f.num("footage(\"scores.csv\").sourceData[1].score", 0.0), 30.5);
    assert_eq!(f.text("footage(\"scores.csv\").sourceData[0].name", 0.0), "Smith, J");
    assert_close!(f.num("footage(\"scores.csv\").dataValue([1, 0])", 0.0), 12.0);
    assert_close!(f.num("footage(\"scores.csv\").dataKeyCount", 0.0), 2.0);
    assert_eq!(f.text("footage(\"scores.csv\").dataKeyNames.join('|')", 0.0), "name|score");
    assert_close!(f.num("footage(\"table.tsv\").dataValue([1, 1])", 0.0), 4.0);
    assert_close!(f.num("footage(\"table.tsv\").sourceText.length", 0.0), 12.0);
    assert!(f.err("footage(\"missing.json\").sourceData").contains("does not exist"));
    // Animated from data: the value follows the CSV row picked by time.
    assert_close!(f.num("footage(\"scores.csv\").dataValue([1, Math.floor(time)])", 1.2), 30.5);
}

#[test]
fn project_and_time_globals() {
    let mut f = fx();
    assert_eq!(f.text("timeToFeetAndFrames(2)", 0.0), "3+12");
    // Path API.
    assert_close!(f.num("createPath([[0, 0], [10, 0]], [[1, 1], [2, 2]], [], false).inTangents()[1][0]", 0.0), 2.0);
    assert_close!(f.num("createPath([[0, 0], [10, 0], [10, 10]], [], [], false).pointOnPath(0.75)[1]", 0.0), 5.0);
    assert_close!(f.num("createPath([[0, 0], [10, 0], [10, 10]], [], [], false).pointOnPath(0.75)[0]", 0.0), 10.0);
    assert_close!(f.num("createPath([[0, 0], [10, 0], [10, 10]], [], [], false).tangentOnPath(0.25)[0]", 0.0), 1.0);
    assert_close!(f.num("createPath([[0, 0], [0, 10]], [], [], false).tangentOnPath(0)[1]", 0.0), 1.0);
    assert_close!(f.num("createPath([[0, 0], [0, 10]], [], [], false).tangentOnPath(1)[1]", 0.0), 1.0);
    assert_close!(f.num("mask(\"Mask 1\").maskPath.pointOnPath(0)[0] - mask(\"Mask 1\").maskPath.points()[0][0]", 0.0), 0.0);
    // Marker keys carry cue points.
    {
        let a = f.a;
        let l = f.layer_mut(a);
        l.markers[0].cue_point = Some(effectcraft_project::CuePoint { name: "go".into(), navigation: false, params: vec![("k".into(), "v".into())] });
    }
    assert_eq!(f.text("thisComp.layer(\"A\").marker.key(1).cuePointName + thisComp.layer(\"A\").marker.key(1).parameters.k", 0.0), "gov");
}

#[test]
fn thousands_of_host_reads_on_one_thread_keep_working() {
    // Every pending host request unwinds through call frames, which leaks boa stack slots; the
    // runtime replaces a context that fills up instead of failing every later expression.
    let f = fx();
    for i in 0..2000 {
        let t = (i % 20) as f64 * 0.05;
        assert_eq!(f.num("effect(\"Slider Control\")(\"Slider\")", t), 42.0, "evaluation {i}");
        assert!(close(f.num("thisComp.layer(\"A\").transform.rotation.valueAtTime(1)", t), 90.0), "evaluation {i}");
        assert_eq!(f.num("function a() { return effect(1)(1); } function b() { return a(); } b() + 1", t), 43.0, "evaluation {i}");
    }
}

#[test]
fn pending_text_style_baseline_setters_are_visible_to_expression_getters() {
    let x = fx();
    assert_eq!(x.num("thisComp.layer('Title').text.sourceText.style.setSuperscript(true).isSuperscript ? 1 : 0", 0.0), 1.0);
    assert_eq!(x.num("thisComp.layer('Title').text.sourceText.style.setSubscript(true).isSubscript ? 1 : 0", 0.0), 1.0);
    assert_eq!(x.num("thisComp.layer('Title').text.sourceText.style.setSuperscript(true).setSubscript(true).isSuperscript ? 1 : 0", 0.0), 0.0);
    assert_eq!(x.num("thisComp.layer('Title').text.sourceText.style.setSuperscript(true).setSubscript(true).isSubscript ? 1 : 0", 0.0), 1.0);
    assert_eq!(x.num("thisComp.layer('Title').text.sourceText.style.setSubscript(true).setSubscript(false).isSubscript ? 1 : 0", 0.0), 0.0);
    assert_eq!(x.num("thisComp.layer('Title').text.sourceText.style.setBaselineOption('superscript').isSuperscript ? 1 : 0", 0.0), 1.0);
    assert_eq!(x.text("var s = text.sourceText.style.setSuperscript(true); s.setText(s.isSuperscript ? 'super' : 'normal')", 0.0), "super");
}

/// The fixture plus a 20×12 solid "Wide", a 48×36 still "Still" (item "still.png") and a precomp
/// layer "Pre" of the 64×32 "Other" comp.
fn implicit_source_fx() -> (Fx, LayerId, LayerId, LayerId) {
    let mut f = fx();
    let main = f.p.comp(f.cid).unwrap().clone();
    let wide = solid(&mut f.p, &main, "Wide", [1.0, 1.0, 0.0], 20, 12);
    let item = f.p.add_item(
        "still.png",
        Label::SeaFoam,
        None,
        ItemKind::Footage(effectcraft_project::Footage {
            path: "still.png".into(),
            kind: effectcraft_project::FootageKind::Still,
            width: 48,
            height: 36,
            has_video: true,
            ..Default::default()
        }),
    );
    let still = build::layer(&mut f.p, &main, "Still", LayerSource::Footage { item }, (48, 36), None);
    let other = f.p.items.values().find(|i| i.name == "Other").unwrap().id;
    let pre = build::layer(&mut f.p, &main, "Pre", LayerSource::Comp { item: other }, (64, 32), None);
    let ids = (wide.id, still.id, pre.id);
    let c = f.p.comp_mut(f.cid).unwrap();
    c.layers.push(wide);
    c.layers.push(still);
    c.layers.push(pre);
    (f, ids.0, ids.1, ids.2)
}

fn num_on(f: &Fx, layer: LayerId, text: &str) -> f64 {
    match f.ev(layer, ROT, text, 0.0) {
        Ok(v) => v.as_f64(),
        Err(e) => panic!("{text}: {e}"),
    }
}

#[test]
fn implicit_source_matches_this_layer_source() {
    let (f, wide, still, pre) = implicit_source_fx();
    let same = "['name', 'width', 'height', 'duration', 'frameDuration', 'pixelAspect']\
                .every(function (k) { return source[k] === thisLayer.source[k]; }) ? 1 : 0";
    for (layer, name, w, h) in [(wide, "Wide", 20.0, 12.0), (still, "still.png", 48.0, 36.0), (pre, "Other", 64.0, 32.0)] {
        assert_close!(num_on(&f, layer, "source.width"), w);
        assert_close!(num_on(&f, layer, "source.height"), h);
        assert_close!(num_on(&f, layer, &format!("source.name == '{name}' ? 1 : 0")), 1.0);
        assert_close!(num_on(&f, layer, same), 1.0);
    }
    assert_close!(num_on(&f, pre, "source.numLayers"), 1.0);
}

#[test]
fn implicit_source_is_null_without_a_source_item() {
    let f = fx();
    for layer in [f.title, f.shape] {
        assert_close!(num_on(&f, layer, "source === null && thisLayer.source === null ? 1 : 0"), 1.0);
        let bare = f.ev(layer, ROT, "source.width", 0.0).unwrap_err();
        let qualified = f.ev(layer, ROT, "thisLayer.source.width", 0.0).unwrap_err();
        assert!(qualified.contains("TypeError"), "{qualified}");
        assert_eq!(bare, qualified);
    }
}

#[test]
fn implicit_source_can_be_shadowed_locally() {
    let (f, wide, ..) = implicit_source_fx();
    assert_close!(num_on(&f, wide, "var source = thisComp.layer('B').source;\nsource.width"), 40.0);
    assert_close!(num_on(&f, wide, "source.height"), 12.0);
}

#[test]
fn implicit_source_follows_the_current_layer() {
    let (f, wide, still, pre) = implicit_source_fx();
    let e = "source === null ? -1 : source.width * 1000 + source.height";
    for _ in 0..2 {
        for (layer, want) in [(wide, 20012.0), (still, 48036.0), (pre, 64032.0), (f.title, -1.0), (f.b, 40040.0)] {
            assert_close!(num_on(&f, layer, e), want);
        }
    }
}

#[test]
fn layer_control_property_stands_for_its_layer() {
    let mut f = fx();
    // Layer A gets a Layer Control ("Map") that points at layer B (#809).
    let spec = effectcraft_effects::find("ec.control.layer").unwrap();
    let mut map = group_push(&mut f.p, |ids| effectcraft_effects::instantiate(spec, ids, "Map", [20.0, 20.0]));
    map.prop_mut("layer").unwrap().value = Value::Layer(Some(f.b.0));
    f.p.comp_mut(f.cid).unwrap().layers[0].props.sub_mut("effects").unwrap().children.push(map.into());
    // effect("Map")(1) is the layer itself: its name, index, transform and value.
    assert_close!(f.num("effect('Map')(1).name == 'B' ? 1 : 0", 0.0), 1.0);
    assert_close!(f.num("effect('Map')(1).index", 0.0), 2.0);
    assert_close!(f.num("effect('Map')(1).transform.position[0]", 0.0), 100.0);
    assert_close!(f.num("effect('Map')(1).value.name == 'B' ? 1 : 0", 0.0), 1.0);
}

#[test]
fn an_empty_layer_control_stands_for_its_own_layer() {
    // In After Effects a Layer Control set to None gives the layer the effect is on: truthy, named
    // and callable as that layer. Rigs test it with `L ? … : …` and then read `L.sourceRectAtTime`.
    let mut f = fx();
    let spec = effectcraft_effects::find("ec.control.layer").unwrap();
    let mut map = group_push(&mut f.p, |ids| effectcraft_effects::instantiate(spec, ids, "Map", [20.0, 20.0]));
    map.prop_mut("layer").unwrap().value = Value::Layer(None);
    f.p.comp_mut(f.cid).unwrap().layers[0].props.sub_mut("effects").unwrap().children.push(map.into());
    assert_close!(f.num("effect('Map')(1) ? 1 : 0", 0.0), 1.0);
    assert_close!(f.num("effect('Map')(1).name == thisLayer.name ? 1 : 0", 0.0), 1.0);
    assert_close!(f.num("effect('Map')(1).index", 0.0), 1.0);
    assert_close!(f.num("var L = effect('Map')(1); L ? L.transform.position[0] : -1", 0.0), 50.0);
    assert_close!(f.num("effect('Map')(1).sourceRectAtTime(time).width == thisLayer.sourceRectAtTime(time).width ? 1 : 0", 0.0), 1.0);
}

#[test]
fn a_layer_parameters_own_expression_reads_its_layer() {
    // An expression on the layer parameter itself: `thisProperty.value` and
    // `thisProperty.valueAtTime(time)` give the layer, as reads from other properties do.
    let mut f = fx();
    let spec = effectcraft_effects::find("ec.control.layer").unwrap();
    let mut empty = group_push(&mut f.p, |ids| effectcraft_effects::instantiate(spec, ids, "Empty", [20.0, 20.0]));
    empty.prop_mut("layer").unwrap().value = Value::Layer(None);
    let mut set = group_push(&mut f.p, |ids| effectcraft_effects::instantiate(spec, ids, "Set", [20.0, 20.0]));
    set.prop_mut("layer").unwrap().value = Value::Layer(Some(f.b.0));
    let fx_group = f.p.comp_mut(f.cid).unwrap().layers[0].props.sub_mut("effects").unwrap();
    fx_group.children.push(empty.into());
    fx_group.children.push(set.into());
    let n = f.p.comp(f.cid).unwrap().layers[0].props.sub("effects").unwrap().children.len();
    let (empty_path, set_path) = (format!("effects/#{}/layer", n - 1), format!("effects/#{n}/layer"));
    // Each expression throws unless it reads the right layer's name.
    for (path, read, want) in [
        (&empty_path, "thisProperty.value", "A"),
        (&empty_path, "thisProperty.valueAtTime(time)", "A"),
        (&set_path, "thisProperty.value", "B"),
        (&set_path, "thisProperty.valueAtTime(time)", "B"),
    ] {
        let e = format!("if ({read}.name !== '{want}') throw new Error('read ' + {read}); value");
        f.ev(f.a, path, &e, 0.0).unwrap_or_else(|err| panic!("{path} {read}: {err}"));
        // After posterizeTime moves the sample time, `value` already holds the layer.
        let e = format!("posterizeTime(1); if ({read}.name !== '{want}') throw new Error('read ' + {read}); value");
        f.ev(f.a, path, &e, 0.5).unwrap_or_else(|err| panic!("posterized {path} {read}: {err}"));
    }
}

#[test]
fn a_collapsed_essential_override_is_the_history_an_expression_reads() {
    use effectcraft_project::essential::{self, EgControl, EgKind, EssentialGraphics};
    use effectcraft_project::{Expression, GroupKind};

    let mut p = Project::default();
    let mut inner = Comp::new(64, 32, FrameRate::FPS_30, Tick::from_seconds_f64(2.0));
    let mut target = solid(&mut p, &inner, "Target", [1.0, 1.0, 1.0], 64, 32);
    let opacity = target.props.prop_mut(OPA).unwrap();
    opacity.keys = vec![Keyframe::new(secs(0.0), Value::Scalar(0.0)), Keyframe::new(secs(1.0), Value::Scalar(100.0))];
    opacity.expr = Some(Expression {
        text: "thisProperty.valueAtTime(0) + thisProperty.numKeys + thisProperty.key(1).value + thisProperty.nearestKey(0.9).value".into(),
        enabled: true,
    });
    let target_id = target.id;
    let opacity_id = opacity.uid;
    inner.layers = vec![target].into();
    inner.essential = Some(EssentialGraphics {
        controls: vec![EgControl {
            id: 1,
            name: "Opacity".into(),
            kind: EgKind::Property { layer: target_id, prop: opacity_id, links: vec![] },
            as_type: None,
        }],
        ..Default::default()
    });
    let inner_id = p.add_item("Inner", Label::Sandstone, None, ItemKind::Comp(inner.into()));

    let mut outer = Comp::new(64, 32, FrameRate::FPS_30, Tick::from_seconds_f64(2.0));
    let mut instance = build::layer(&mut p, &outer, "Inner", LayerSource::Comp { item: inner_id }, (64, 32), None);
    let mut next = p.next_id;
    let mut ids = Ids(&mut next);
    let mut control = ids.prop(&essential::match_id(1), "Opacity", Value::Scalar(20.0));
    control.keys = vec![Keyframe::new(secs(0.0), Value::Scalar(20.0)), Keyframe::new(secs(1.0), Value::Scalar(50.0))];
    let mut group = ids.group(essential::GROUP, "Essential Properties");
    group.kind = GroupKind::Essential { overridden: vec![control.uid] };
    group.children.push(control.into());
    instance.props.children.push(group.into());
    p.next_id = next;
    instance.switches.collapse = true;
    outer.layers = vec![instance].into();
    let outer_id = p.add_item("Outer", Label::Sandstone, None, ItemKind::Comp(outer.into()));

    // The flattened path replaces the target property's keys with the instance override's.
    let ctx = EvalCtx::new(&p, outer_id, p.comp(outer_id).unwrap(), secs(0.25));
    let outer_layer = &ctx.comp.layers[0];
    let overrides = effectcraft_render::essential_overrides(&ctx, outer_layer);
    let flat = essential::with_overrides(&p, inner_id, &overrides).unwrap();
    let mut flat_ctx = EvalCtx::new(&flat, inner_id, flat.comp(inner_id).unwrap(), secs(0.25));
    flat_ctx.expr = Some(&Expressions);
    let flat_target = flat_ctx.comp.layer(target_id).unwrap();
    let flat_value = flat_ctx.value(flat_target, flat_target.props.prop(OPA).unwrap()).as_f64();

    // The collapsed path carries the same history in its override. An expression on the target
    // reads that effective history, just as it does on the flattened path.
    let mut r = Renderer::new(&p, &NoFootage, RenderOpts::default());
    r.expr = Some(&Expressions);
    let mut collapsed_ctx = EvalCtx::new(&p, outer_id, p.comp(outer_id).unwrap(), secs(0.25));
    collapsed_ctx.expr = Some(&Expressions);
    let outer_layer = &collapsed_ctx.comp.layers[0];
    let collapsed = r.collapsed(&collapsed_ctx, outer_layer).expect("the precomp collapses");
    let (_, nested_ctx) = r.collapse_into(&collapsed_ctx, outer_layer, &collapsed, 1.0).unwrap();
    let nested_target = nested_ctx.comp.layer(target_id).unwrap();
    let collapsed_value = nested_ctx.value(nested_target, nested_target.props.prop(OPA).unwrap()).as_f64();

    assert_close!(flat_value, 92.0);
    assert_close!(collapsed_value, flat_value);
}

#[test]
fn time_to_frames_rounds_durations_away_from_zero() {
    let f = fx();
    // Adobe's public expression reference distinguishes durations from absolute times.
    // Expected integer counts are literal values, independent of the implementation.
    for (expression, expected) in [
        ("timeToFrames(-0.01, 24, true)", -1.0),
        ("timeToFrames(-0.05, 24, true)", -2.0),
        ("timeToFrames(0, 24, true)", 0.0),
        ("timeToFrames(-0.125, 24, true)", -3.0),
        ("timeToFrames(0.125, 24, true)", 3.0),
        ("timeToFrames(0.01, 24, true)", 1.0),
        ("timeToFrames(0.05, 24, true)", 2.0),
    ] {
        assert_eq!(f.num(expression, 0.0), expected, "{expression}");
    }
}

#[test]
fn time_to_frames_rounds_absolute_times_toward_negative_infinity() {
    let f = fx();
    for (expression, expected) in [
        ("timeToFrames(-0.01, 24, false)", -1.0),
        ("timeToFrames(-0.05, 24, false)", -2.0),
        ("timeToFrames(0, 24, false)", 0.0),
        ("timeToFrames(-0.125, 24, false)", -3.0),
        ("timeToFrames(0.125, 24, false)", 3.0),
        ("timeToFrames(0.01, 24, false)", 0.0),
        ("timeToFrames(0.05, 24, false)", 1.0),
    ] {
        assert_eq!(f.num(expression, 0.0), expected, "{expression}");
    }
}

#[test]
fn time_to_frames_preserves_default_arguments() {
    let f = fx();
    // The fixture's composition is 30 fps with displayStartTime = 0.
    for (expression, evaluation_time, expected) in [
        ("timeToFrames(0.01, 24)", 0.0, 0.0),
        ("timeToFrames(-0.01, 24)", 0.0, -1.0),
        ("timeToFrames(0.05)", 0.0, 1.0),
        ("timeToFrames()", 0.0, 0.0),
        ("timeToFrames()", 0.05, 1.0),
        ("timeToFrames(undefined, 24, true)", 0.05, 2.0),
        ("timeToFrames(0.05, undefined, true)", 0.0, 2.0),
    ] {
        assert_eq!(f.num(expression, evaluation_time), expected, "{expression} at {evaluation_time}s");
    }
}

#[test]
fn time_to_frames_preserves_coercion_and_small_durations() {
    let f = fx();
    // Duration rounding must not erase tiny nonzero values; absolute times keep the existing tolerance.
    for (expression, expected) in [
        ("timeToFrames('0.05', '24', false)", 1.0),
        ("timeToFrames('0.05', '24', true)", 2.0),
        ("timeToFrames('-0.05', '24', true)", -2.0),
        ("timeToFrames(null, 24, true)", 0.0),
        ("timeToFrames(0.05, null, true)", 0.0),
        ("timeToFrames(0.05, 0, true)", 0.0),
        ("timeToFrames(31 / 24 - 5 / 24, 24, true)", 26.0),
        ("timeToFrames(5 / 24 - 31 / 24, 24, true)", -26.0),
        ("timeToFrames(-1e-10, 24, false)", 0.0),
        ("1 / timeToFrames(-0, 24, true) === Infinity ? 1 : 0", 1.0),
        ("isNaN(timeToFrames(NaN, 24, true)) ? 1 : 0", 1.0),
        ("timeToFrames(Infinity, 24, true) === Infinity ? 1 : 0", 1.0),
        ("timeToFrames(-Infinity, 24, true) === -Infinity ? 1 : 0", 1.0),
        ("var calls = 0; var t = {valueOf: function () { calls++; return 0.05; }}; timeToFrames(t, 24, true) + 100 * calls", 102.0),
    ] {
        assert_eq!(f.num(expression, 0.0), expected, "{expression}");
    }
}

#[test]
fn timecode_strings_round_like_time_to_frames() {
    let f = fx();
    // Same rule as timeToFrames: absolute times round toward negative infinity, durations away from zero.
    for (expression, expected) in [
        ("timeToTimecode(0.01, 24)", "0:00:00:00"),
        ("timeToTimecode(0.01, 24, true)", "0:00:00:01"),
        ("timeToTimecode(61.01, 30, true)", "0:01:01:01"),
        ("timeToTimecode(-0.01, 24)", "-0:00:00:01"),
        ("timeToTimecode(-0.01, 24, true)", "-0:00:00:01"),
        ("timeToTimecode(-1e-10, 24)", "0:00:00:00"),
        ("timeToCurrentFormat(0.01, 30, true)", "0:00:00:01"),
        ("timeToCurrentFormat(1, 29.97, true)", "0:00:01:00"),
        ("timeToTimecode(2, 29.97)", "0:00:01:29"),
        ("timeToFeetAndFrames(0.01, 24, 16)", "0+00"),
        ("timeToFeetAndFrames(0.01, 24, 16, true)", "0+01"),
        ("timeToFeetAndFrames(-0.01, 24, 16)", "-0+01"),
    ] {
        assert_eq!(f.text(expression, 0.0), expected, "{expression}");
    }
}

#[test]
fn timecode_formatters_ignore_a_user_defined_time_to_frames() {
    let f = fx();
    // The runtime is reused, so each case puts the original back, even when the formatter throws.
    for (call, expected) in [
        ("timeToTimecode(0.01, 24, true)", "0:00:00:01"),
        ("timeToTimecode(-0.01, 24)", "-0:00:00:01"),
        ("timeToCurrentFormat(0.01, 30, true)", "0:00:00:01"),
        ("timeToFeetAndFrames(0.01, 24, 16, true)", "0+01"),
        ("timeToFeetAndFrames(-0.01, 24, 16)", "-0+01"),
    ] {
        let expression = format!(
            "var saved = timeToFrames; timeToFrames = function () {{ return 7; }}; \
             var out; try {{ out = {call}; }} finally {{ timeToFrames = saved; }} out"
        );
        assert_eq!(f.text(&expression, 0.0), expected, "{call}");
    }
    // The stand-in is gone again: timeToFrames is the built-in one.
    assert_eq!(f.num("timeToFrames(0.05, 24, true)", 0.0), 2.0);
}

#[test]
fn current_format_default_rate_is_the_exact_comp_rate() {
    let mut f = fx();
    f.p.comp_mut(f.cid).unwrap().frame_rate = FrameRate::FPS_29_97;
    // One frame duration is one frame, not two (it would be with the rate rounded to 30).
    assert_eq!(f.text("timeToCurrentFormat(thisComp.frameDuration, undefined, true)", 0.0), "0:00:00:01");
    assert_eq!(f.text("timeToCurrentFormat(thisComp.frameDuration * 30, undefined, true)", 0.0), "0:00:01:00");
}

/// A layer is a property group too, as in After Effects: `thisLayer("transform")`, another
/// layer's `("effects")("Slider Control")` or `(1)`, as the pick whip writes them with Compact
/// English off (they failed: "not a callable function"). It is still a layer.
#[test]
fn layers_are_callable_property_groups() {
    let f = fx();
    assert_close!(f.num("thisLayer(\"transform\")(\"opacity\")", 0.0), 100.0);
    assert_close!(f.num("thisComp.layer(\"A\")(\"effects\")(\"ec.control.slider\")(\"slider\")", 0.0), 42.0);
    assert_close!(f.num("thisComp.layer(\"A\")(\"effects\")(\"Slider Control\")(1)", 0.0), 42.0);
    assert_close!(f.num("thisComp.layer(1)(\"effects\")(1)(1)", 0.0), 42.0);
    // Its own name, index and methods, and a layer as the result still reads as its index.
    assert_close!(f.num("thisLayer.name == \"A\" ? thisComp.layer(\"B\").index : 0", 0.0), 2.0);
    assert_close!(f.num("thisComp.layer(\"B\")", 0.0), 2.0);
    assert_close!(f.num("thisComp.layer(thisComp.layer(\"B\"), -1).index", 0.0), 1.0);
    assert!(f.err("thisLayer(\"nope\")").contains("no property"), "{}", f.err("thisLayer(\"nope\")"));
}

/// A layer is kept from one evaluation to the next (it is dear to make) but reads the project
/// afresh in each, and an expression's own fields on it don't reach the next one.
#[test]
fn a_kept_layer_reads_the_project_again() {
    let mut f = fx();
    let first = "thisComp.layer(\"B\").index * 10 + thisComp.layer(2).name.length";
    assert_close!(f.num(first, 0.0), 21.0);
    f.layer_mut(f.b).name = "Bee".into();
    f.p.comp_mut(f.cid).unwrap().layers.swap(0, 1);
    assert_close!(f.num("thisComp.layer(\"Bee\").index * 10 + thisComp.layer(2).name.length", 0.0), 11.0);
    assert_close!(f.num("thisLayer.index", 0.0), 2.0);
    f.ev(f.a, ROT, "thisLayer.mine = 5; 0", 0.0).unwrap();
    assert_close!(f.num("thisLayer.mine === undefined ? 1 : 0", 0.0), 1.0);
    f.ev(f.a, ROT, "var L = thisLayer; L.__c = 'x'; L.__l = 99; L.__i = ['Z', 7]; L.__s = __S; 0", 0.0).unwrap();
    assert_close!(f.num("thisLayer.index * 10 + thisLayer.name.length", 0.0), 21.0);
    f.ev(f.a, ROT, "var L = thisLayer; delete L.__c; delete L.__l; delete L.__i; delete L.__s; 0", 0.0).unwrap();
    assert_close!(f.num("thisLayer.index * 10 + thisLayer.name.length", 0.0), 21.0);
    f.ev(f.a, ROT, "Object.freeze(thisLayer); 0", 0.0).unwrap();
    f.layer_mut(f.a).name = "Ay".into();
    f.p.comp_mut(f.cid).unwrap().layers.swap(0, 1);
    assert_close!(f.num("thisLayer.index * 10 + thisLayer.name.length", 0.0), 12.0);
}

/// The kept layers are bounded: past the bound a layer isn't kept, an evaluation that makes more
/// layers than are kept still sees one object for each layer it had kept, and the evaluations
/// after it, which start over, read the right layers.
#[test]
fn the_kept_layers_are_bounded() {
    let f = fx();
    let same = "(thisLayer === thisComp.layer(thisLayer.index) ? 1 : 0)";
    let many =
        format!("var c = thisLayer.__c;\nfor (var i = 0; i < 5000; i++) __layer(c, 100000 + i);\n{same} * 10 + (__layer(c, 1e6) === __layer(c, 1e6) ? 0 : 1)");
    assert_close!(f.num(&many, 0.0), 11.0);
    assert_close!(f.num(&format!("{same} * 100 + thisLayer.index * 10 + thisLayer.name.length"), 0.0), 111.0);
}

/// A change to `Object.prototype` doesn't reach the kept layers: a frozen object put there under
/// the comp's id, before any of its layers is kept, doesn't stop them being kept.
#[test]
fn the_kept_layers_dont_go_through_object_prototype() {
    let f = fx();
    f.ev(f.a, ROT, "try { Object.prototype[thisComp.__c] = Object.freeze({}); } catch (e) {} 0", 0.0).unwrap();
    assert_close!(f.num("thisLayer === thisComp.layer(thisLayer.index) ? 1 : 0", 0.0), 1.0);
}

/// The prelude is kept from one evaluation to the next, so an expression can't change its object
/// model or internals for the ones after it.
#[test]
fn an_expression_cant_change_the_prelude_for_the_next() {
    let f = fx();
    let read = "[thisComp.layer(1).index, thisLayer.index, thisLayer('transform').property('rotation').value,                 thisLayer.transform.opacity.value, thisProject.bitsPerChannel, comp(thisComp.name).numLayers, width]";
    let before = f.ev(f.a, ROT, read, 0.5).unwrap();
    let attacks = [
        "Comp.prototype.layer = function () { return 0; }",
        "Object.getPrototypeOf(thisLayer).index = 0",
        "Object.getPrototypeOf(thisLayer('transform')).property = function () { return 0; }",
        "Object.getPrototypeOf(thisLayer.transform.opacity).value = 0",
        "Comp = function () {}",
        "Prop = function () {}",
        "thisProject = null",
        "__h = function () { return null; }",
        "__layer = function () { return null; }",
        "__child = function () {}",
        "delete __mkProp",
        "delete thisLayer",
        "delete thisComp",
        "delete width",
        "Object.defineProperty(globalThis, 'thisComp', { get: function () { return 0; } })",
    ];
    for a in attacks {
        f.ev(f.a, ROT, &format!("try {{ {a} }} catch (e) {{}} 0"), 0.0).unwrap();
        assert_eq!(f.ev(f.a, ROT, read, 0.5).unwrap(), before, "after `{a}`");
    }
}

mod ae_layer_order;
mod ae_match_names;
mod layer_param_call;
mod line_endings;
mod property_group;
mod source_time;

/// Layer A with an old-format CC Ball Action: Scatter Motion saved as `instabilityState`
/// ("Instability State"), opened through the migration (#3197). Scatter Motion is 37 and keyed
/// 10 at 0 s, 50 at 2 s.
fn old_ball_action() -> Fx {
    let mut f = fx();
    let spec = effectcraft_effects::find("ec.sim.ccballaction").unwrap();
    let mut g = group_push(&mut f.p, |ids| effectcraft_effects::instantiate(spec, ids, "CC Ball Action", [20.0, 20.0]));
    let sm = g.prop_mut("scatterMotion").unwrap();
    sm.value = Value::Scalar(37.0);
    sm.keys = vec![Keyframe::new(Tick::ZERO, Value::Scalar(10.0)), Keyframe::new(secs(2.0), Value::Scalar(50.0))];
    sm.match_id = "instabilityState".into();
    sm.name = "Instability State".into();
    let mut next = f.p.next_id;
    assert!(effectcraft_effects::migrate::upgrade_instance(spec, &mut g, &mut Ids(&mut next), [20.0, 20.0]));
    f.p.next_id = next;
    assert!(g.prop("scatterMotion").is_some(), "the migration renamed the parameter");
    f.p.comp_mut(f.cid).unwrap().layers[0].props.sub_mut("effects").unwrap().children.push(g.into());
    f
}

#[test]
fn old_parameter_names_still_resolve_in_expressions() {
    let f = old_ball_action();
    for name in ["Instability State", "instabilityState", "instability state", "InstabilityState"] {
        // Keyframes still apply: the keyed value at 0 s, not the stored 37.
        assert_close!(f.num(&format!("effect('CC Ball Action')('{name}')"), 0.0), 10.0);
        assert_close!(f.num(&format!("effect('CC Ball Action')('{name}')"), 2.0), 50.0);
        assert_close!(f.num(&format!("effect('CC Ball Action')('{name}').valueAtTime(2)"), 0.0), 50.0);
    }
    // Current names read the same property, unchanged.
    for name in ["Scatter Motion", "scatterMotion"] {
        assert_close!(f.num(&format!("effect('CC Ball Action')('{name}')"), 0.0), 10.0);
    }
}

/// Particle Emitter 3D's Rotation Speed keeps its label with the unit: expressions written with it
/// (the pick whip writes display names) still resolve after a saved instance is brought up to date.
#[test]
fn emitter_3d_rotation_speed_keeps_its_label_in_expressions() {
    let mut f = fx();
    let spec = effectcraft_effects::find("ec.sim.ccparticleworld").unwrap();
    let mut g = group_push(&mut f.p, |ids| effectcraft_effects::instantiate(spec, ids, "Particle Emitter 3D", [20.0, 20.0]));
    // As saved before the upgrade, then opened.
    g.prop_mut("particle/rotation/speed").unwrap().name = "Rotation Speed (°/s)".into();
    let mut next = f.p.next_id;
    effectcraft_effects::migrate::upgrade_instance(spec, &mut g, &mut Ids(&mut next), [20.0, 20.0]);
    f.p.next_id = next;
    f.p.comp_mut(f.cid).unwrap().layers[0].props.sub_mut("effects").unwrap().children.push(g.into());
    let speed = f.num("effect('Particle Emitter 3D')('Particle')('Rotation')('Rotation Speed (°/s)')", 0.0);
    assert_close!(speed, f.num("effect('Particle Emitter 3D')('Particle')('Rotation')('speed')", 0.0));
}

#[test]
fn old_parameter_name_follows_the_parameter_expression() {
    let mut f = old_ball_action();
    let p = f.p.comp_mut(f.cid).unwrap().layers[0].props.prop_mut("effects/#2/scatterMotion");
    let p = match p {
        Some(p) => p,
        None => panic!("scatterMotion at effects/#2"),
    };
    p.expr = Some(Expression { text: "123".into(), enabled: true });
    assert_close!(f.num("effect('CC Ball Action')('Instability State')", 0.0), 123.0);
}

#[test]
fn unknown_parameter_names_still_fail() {
    let f = old_ball_action();
    assert!(f.ev(f.a, ROT, "effect('CC Ball Action')('No Such Thing')", 0.0).is_err());
    // Old names only exist on the effect they were renamed on.
    assert!(f.ev(f.a, ROT, "effect('Slider Control')('Instability State')", 0.0).is_err());
}

/// Every in-group rename in the alias table keeps resolving by its old id and display name.
#[test]
fn every_in_group_alias_resolves_by_its_old_name() {
    let mut n = 0;
    for (effect, old, new) in effectcraft_effects::migrate::PARAM_ID_ALIASES {
        if old.contains('/') || new.contains('/') {
            continue;
        }
        let Some(spec) = effectcraft_effects::find(effect) else { continue };
        let mut f = fx();
        let g = group_push(&mut f.p, |ids| effectcraft_effects::instantiate(spec, ids, "Probe", [20.0, 20.0]));
        f.p.comp_mut(f.cid).unwrap().layers[0].props.sub_mut("effects").unwrap().children.push(g.into());
        let (new_name, kind) = {
            let l = &f.p.comp(f.cid).unwrap().layers[0];
            let p = l.props.prop(&format!("effects/#2/{new}")).unwrap();
            (p.name.clone(), p.value.clone())
        };
        if !matches!(kind, Value::Scalar(_)) {
            continue;
        }
        let a = f.ev(f.a, ROT, &format!("effect('Probe')('{old}')"), 0.0).unwrap();
        let b = f.ev(f.a, ROT, &format!("effect('Probe')('{new_name}')"), 0.0).unwrap();
        assert_eq!(a, b, "{effect}: {old}");
        n += 1;
    }
    assert!(n >= 1);
}

/// An effect parameter by its After Effects match name, as rig scripts' expressions write it.
#[test]
fn effect_parameter_resolves_by_after_effects_numbered_match_name() {
    let f = fx();
    assert_close!(f.num("effect(\"Slider Control\")(\"ADBE Slider Control-0001\")", 0.0), 42.0);
    assert!(f.ev(f.a, ROT, "effect('Slider Control')('ADBE Slider Control-0002')", 0.0).is_err());
    assert!(f.ev(f.a, ROT, "effect('Slider Control')('Slider-1')", 0.0).is_err());
}

/// Viewport clipping must never affect layer-space expression reads (#1388).
#[test]
fn sample_image_reads_3d_shape_behind_camera_before_and_after_effects() {
    let mut p = Project::default();
    let comp = Comp::new(100, 100, FrameRate::FPS_30, Tick::from_seconds_f64(1.0));
    let mut layer = build::layer(&mut p, &comp, "Shape", LayerSource::Shape, (100, 100), None);
    let mut next = p.next_id;
    let mut ids = build::Ids(&mut next);
    let rect = build::shape_rect(&mut ids, [40.0, 40.0], [0.0, 0.0], 0.0);
    let fill = build::shape_fill(&mut ids, [1.0, 0.0, 0.0, 1.0]);
    let group = build::shape_group(&mut ids, "Box", vec![rect, fill]);
    layer.props.sub_mut("contents").unwrap().children.push(group.into());
    p.next_id = next;
    layer.switches.three_d = true;
    layer.props.prop_mut("transform/position").unwrap().value = Value::Vec3([50.0, 50.0, -300.0]);
    let cid = p.add_item("C", Label::Sandstone, None, ItemKind::Comp(comp.into()));
    p.comp_mut(cid).unwrap().layers.push(layer);
    let comp = p.comp(cid).unwrap();
    let layer = &comp.layers[0];
    let ctx = EvalCtx::new(&p, cid, comp, Tick::ZERO);
    for post in [false, true] {
        let pixel = crate::sample::sample_image(ctx, cid, layer, [0.0, 0.0], [0.5, 0.5], post, 0.0).unwrap();
        assert!(pixel[0] > 0.99 && pixel[3] > 0.99, "postEffect={post}: {pixel:?}");
    }
}

/// After Effects' own text presets link animators this way (3D Flutter In, Radial Flare In, Autumn).
#[test]
fn text_animators_are_reached_as_in_after_effects() {
    let mut p = Project::default();
    let comp = Comp::new(400, 200, FrameRate::FPS_30, Tick::from_seconds_f64(2.0));
    let cid = p.add_item("Main", Label::Sandstone, None, ItemKind::Comp(comp.clone().into()));
    let mut l = build::layer(&mut p, &comp, "T", LayerSource::Text, (400, 200), None);
    let mut next = p.next_id;
    let mut ids = Ids(&mut next);
    let props = build::text_anim_props(&mut ids, "position", false);
    let mut a = build::text_animator(&mut ids, "Animator 1", props);
    a.group_mut("selectors/#1").unwrap().get_mut("start").unwrap().value = Value::Scalar(30.0);
    let position =
        a.group_mut("properties").unwrap().children.iter_mut().find_map(|n| if let effectcraft_project::Node::Prop(p) = n { Some(p) } else { None }).unwrap();
    position.value = Value::Vec2([7.0, 9.0]);
    let sel = build::expression_selector(&mut ids, "Words");
    let wiggly = build::wiggly_selector(&mut ids, "Wiggly Selector 1");
    a.sub_mut("selectors").unwrap().children.push(sel.into());
    a.sub_mut("selectors").unwrap().children.push(wiggly.into());
    p.next_id = next;
    l.props.group_mut("text/animators").unwrap().children.push(a.into());
    p.comp_mut(cid).unwrap().layers.push(l);
    let comp = p.comp(cid).unwrap();
    let layer = &comp.layers[0];
    let ctx = EvalCtx::new(&p, cid, comp, Tick::ZERO);
    let ev = |path: &str, text: &str| {
        let prop = layer.props.prop(path).unwrap();
        crate::evaluate(&Expressions, &ctx, layer, prop, &prop.value, text)
    };
    let num = |text: &str| match ev("transform/rotation", text) {
        Ok(Value::Scalar(x)) => x,
        other => panic!("{text}: {other:?}"),
    };
    assert_close!(num("text.animator('Animator 1').selector('Range Selector 1').start"), 30.0);
    assert_close!(num("text.animator('Animator 1').property.position[1]"), 9.0);
    assert_close!(num("text.animator('Animator 1').property('Selectors')('Range Selector 1').start"), 30.0);
    assert_close!(num("text.animator('Animator 1').selector('Wiggly Selector 1').wigglesSecond"), 2.0);
    // One number sets an Expression Selector's whole Amount.
    assert_eq!(ev("text/animators/#1/selectors/#2/amount", "40"), Ok(Value::Vec3([40.0; 3])));
}
