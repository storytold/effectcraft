//! After Effects-compatible expressions on the boa JavaScript engine.
//!
//! [`Expressions`] implements [`ExprHost`] so the renderer can evaluate property expressions:
//!
//! ```text
//! let host = effectcraft_expr::Expressions;
//! let mut r = Renderer::new(&project, &NoFootage, RenderOpts::default());
//! r.expr = Some(&host);
//! ```
//!
//! * **Language**: JavaScript plus AE's legacy array maths (`value + [10, 0]`, `[1, 2] * 2`),
//!   implemented by rewriting `+ - * /` into helper calls ([`rewrite`]). The last evaluated
//!   statement is the result (`var x = …; x`, `if/else` blocks).
//! * **Object model** (`prelude.js`): `time`, `value`, `thisComp`, `thisLayer`, `thisProperty`,
//!   `comp(name)`, layer attributes (`index`, `inPoint`, `width`, `transform`, `effect(…)(…)`,
//!   `mask`, `content`, `text.sourceText`, `marker`, `toComp`/`fromComp`/`toWorld`/`fromWorld`,
//!   `sourceRectAtTime`), property methods (`valueAtTime`, `velocityAtTime`, `speedAtTime`, `key`,
//!   `nearestKey`, `numKeys`, `wiggle`, `temporalWiggle`, `smooth`, `loopIn/Out[Duration]`) and the
//!   global helpers (`linear`/`ease`/`easeIn`/`easeOut`, `random`/`gaussRandom`/`seedRandom`/
//!   `noise`, vector maths, `clamp`, `lookAt`, time and colour conversions, `posterizeTime`),
//!   plus `bezier`, a CSS-style cubic-Bezier easing helper that After Effects does not have.
//! * **Determinism**: `wiggle` and `random` are seeded by layer index, property uid (and time /
//!   `seedRandom`), so frames render identically on every thread and platform.
//! * **Runtime**: one boa `Context` per thread with compiled scripts cached by text. Scripts read
//!   the project through memoized host requests (see [`host`]), so nothing borrowed ever enters
//!   the JS heap. Expressions reading each other nest up to [`MAX_DEPTH`] levels; one that needs
//!   its own value fails at once, and one evaluation (reads included) runs at most [`MAX_RUNS`]
//!   scripts for at most [`MAX_TIME`]. Text nested deeper than the parser's stack allows is refused
//!   ([`rewrite::MAX_NESTING`]); a seeded fuzzer (`tests/fuzz.rs`) keeps all of this honest.

#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

pub mod host;
mod noise;
pub mod rewrite;
mod runtime;
mod sample;

use std::sync::atomic::{AtomicBool, Ordering};

use effectcraft_keyframe::Value;
use effectcraft_project::{ItemId, Layer, LayerId, Project, Property, Uid};
use effectcraft_render::{EvalCtx, ExprHost};
use effectcraft_time::Tick;

use host::{Own, Req, Resolver, prop_dims, value_resp};
use runtime::{Begin, FRAMES, Frame, Owner, RUNS, Run, VALUES};

/// Maximum nesting of expressions that read other expressions (cycles stop here).
pub const MAX_DEPTH: usize = 16;
/// Maximum script re-runs while answering host requests.
const MAX_PASSES: usize = 2000;
/// Maximum script runs for one outermost evaluation, the expressions it reads included: reads
/// that fan out (an expression reading two values whose expressions each read two more…) grow
/// exponentially with [`MAX_DEPTH`] and would hang the frame.
pub const MAX_RUNS: usize = 20_000;
/// Longest one outermost evaluation may take (its script runs and the expressions it reads),
/// checked between runs and while a script runs: endless or very long loops, and a script that
/// loops a while and then reads many values (re-running the loop once per value), stop here.
/// Native builds only (the web build has no clock here; loops stop at the loop limit there).
pub const MAX_TIME: std::time::Duration = std::time::Duration::from_secs(5);

/// Start the work budget of an outermost evaluation.
fn budget_start() {
    VALUES.with(|v| v.borrow_mut().clear());
    RUNS.with(|r| r.set(0));
    #[cfg(not(target_arch = "wasm32"))]
    runtime::STARTED.with(|s| s.set(Some(std::time::Instant::now())));
}

/// An error once the outermost evaluation has used up its runs or its time.
fn budget_left() -> Result<(), String> {
    if RUNS.with(|r| r.get()) >= MAX_RUNS {
        return Err("Error: expression reads too many other expressions' values (circular or fanning-out references?)".into());
    }
    if runtime::out_of_time() {
        return Err(runtime::TIMED_OUT.into());
    }
    Ok(())
}

/// The expression engine (stateless; runtimes are per thread).
#[derive(Clone, Copy, Debug, Default)]
pub struct Expressions;

impl ExprHost for Expressions {
    fn eval(&self, ctx: &EvalCtx, layer: &Layer, prop: &Property, value: &Value) -> Result<Value, String> {
        match &prop.expr {
            Some(e) => evaluate(self, ctx, layer, prop, value, &e.text),
            None => Ok(value.clone()),
        }
    }

    fn cycles_through(&self, ctx: &EvalCtx, layer: &Layer, prop: &Property, watched: Uid) -> Option<bool> {
        let watch = Watch { watched, cycle: AtomicBool::new(false), failed: AtomicBool::new(false) };
        // Its own value doesn't matter, only what it asks for on the way.
        let _ = sample::apart(|| watch.eval(ctx, layer, prop, &prop.value_at(layer.layer_time(ctx.time))));
        let cycle = watch.cycle.into_inner();
        (cycle || !watch.failed.into_inner()).then_some(cycle)
    }

    fn eval_text_selector(&self, ctx: &EvalCtx, layer: &Layer, prop: &Property, index: usize, total: usize, selector: [f64; 3]) -> Result<[f64; 3], String> {
        text_selector(self, ctx, layer, prop, [index as f64 + 1.0, total as f64], selector)
    }
}

/// A text Expression Selector's amount ([`ExprHost::eval_text_selector`]); other properties'
/// expressions are evaluated through `host`.
fn text_selector(host: &dyn ExprHost, ctx: &EvalCtx, layer: &Layer, prop: &Property, index_total: [f64; 2], selector: [f64; 3]) -> Result<[f64; 3], String> {
    let Some(e) = prop.expr.as_ref().filter(|_| prop.has_expression()) else {
        let v = prop.value_at(layer.layer_time(ctx.time)).components();
        return Ok([v.first().copied().unwrap_or(100.0), v.get(1).copied().unwrap_or(100.0), v.get(2).copied().unwrap_or(100.0)]);
    };
    let value = prop.value_at(layer.layer_time(ctx.time));
    let out = evaluate_out(host, ctx, layer, prop, &value, &e.text, TextSelector { index_total, value: selector })?;
    let num = |o: &runtime::Out| match o {
        runtime::Out::Num(x) => Some(*x),
        runtime::Out::Bool(b) => Some(if *b { 100.0 } else { 0.0 }),
        _ => None,
    };
    let r = match &out {
        runtime::Out::Arr(items) => {
            let g = |i: usize| items.get(i).and_then(num).or_else(|| items.first().and_then(num));
            [g(0), g(1), g(2)]
        }
        o => [num(o); 3],
    };
    match r {
        [Some(a), Some(b), Some(c)] if a.is_finite() && b.is_finite() && c.is_finite() => Ok([a, b, c]),
        _ => Err("Error: expression selector amount must be a number or an array of numbers".into()),
    }
}

/// [`Expressions`] that notes when one needs its own value through the property `watched`, and when
/// one stops with an error: who asked for that one gets its keyframed value and goes on.
struct Watch {
    watched: Uid,
    cycle: AtomicBool,
    failed: AtomicBool,
}

impl Watch {
    fn note<T>(&self, done: Result<T, String>) -> Result<T, String> {
        self.failed.fetch_or(done.is_err(), Ordering::Relaxed);
        done
    }

    /// Whether `prop` is asked for while it is being worked out, with `watched` on the way.
    fn look(&self, ctx: &EvalCtx, layer: &Layer, prop: &Property) {
        let cycle = FRAMES.with(|f| {
            let f = f.borrow();
            let owners = f.iter().filter_map(|fr| fr.owner.as_ref());
            let mut since = owners.skip_while(|o| (o.comp, o.layer, o.uid, o.time) != (ctx.comp_id.0, layer.id.0, prop.uid, ctx.time));
            since.any(|o| o.uid == self.watched)
        });
        self.cycle.fetch_or(cycle, Ordering::Relaxed);
    }
}

impl ExprHost for Watch {
    fn eval(&self, ctx: &EvalCtx, layer: &Layer, prop: &Property, value: &Value) -> Result<Value, String> {
        self.look(ctx, layer, prop);
        match &prop.expr {
            Some(e) => self.note(evaluate(self, ctx, layer, prop, value, &e.text)),
            None => Ok(value.clone()),
        }
    }

    fn eval_text_selector(&self, ctx: &EvalCtx, layer: &Layer, prop: &Property, index: usize, total: usize, selector: [f64; 3]) -> Result<[f64; 3], String> {
        self.look(ctx, layer, prop);
        self.note(text_selector(self, ctx, layer, prop, [index as f64 + 1.0, total as f64], selector))
    }
}

/// Pops the evaluation frame on every exit path.
struct FrameGuard;
impl Drop for FrameGuard {
    fn drop(&mut self) {
        FRAMES.with(|f| f.borrow_mut().pop());
    }
}

/// What the value of an expression read by another one depends on: the expression, its time and
/// which evaluations are under way (a read of one of those falls back to its keyframed value). A
/// rig whose joints all read each other needs the same few values thousands of times. `None` for
/// an outermost evaluation, and inside a sampleImage render, which logs the files it reads.
fn nested_key(ctx: &EvalCtx, layer: &Layer, prop: &Property, text: &str) -> Option<u64> {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let hash = |o: &Owner| {
        let mut h = DefaultHasher::new();
        o.hash(&mut h);
        h.finish()
    };
    let mut under_way: Vec<u64> = FRAMES.with(|f| f.borrow().iter().filter_map(|fr| fr.owner.as_ref().map(hash)).collect());
    if under_way.is_empty() || sample::rendering() {
        return None;
    }
    under_way.sort_unstable();
    under_way.push(hash(&Owner { comp: ctx.comp_id.0, layer: layer.id.0, uid: prop.uid, time: ctx.time, text: text.to_string() }));
    let mut h = DefaultHasher::new();
    under_way.hash(&mut h);
    Some(h.finish())
}

/// Evaluate `text` as the expression of `prop` on `layer` at `ctx.time`, given its keyframed
/// `value`. Other properties' expressions are evaluated through `host`.
pub fn evaluate(host: &dyn ExprHost, ctx: &EvalCtx, layer: &Layer, prop: &Property, value: &Value, text: &str) -> Result<Value, String> {
    let key = nested_key(ctx, layer, prop, text);
    if let Some(v) = key.and_then(|k| VALUES.with(|v| v.borrow().get(&k).filter(|(given, _)| given == value).map(|(_, v)| v.clone()))) {
        return Ok(v);
    }
    let out = evaluate_out(host, ctx, layer, prop, value, text, TextSelector { index_total: [1.0, 1.0], value: [100.0; 3] })?;
    let result = runtime::to_value(&out, value)?;
    if let Some(k) = key {
        VALUES.with(|v| v.borrow_mut().insert(k, (value.clone(), result.clone())));
    }
    Ok(result)
}

/// Expression Selector state: `[textIndex, textTotal]` and `selectorValue`.
struct TextSelector {
    index_total: [f64; 2],
    value: [f64; 3],
}

/// Run an expression and return the raw script result.
fn evaluate_out(
    host: &dyn ExprHost,
    ctx: &EvalCtx,
    layer: &Layer,
    prop: &Property,
    value: &Value,
    text: &str,
    text_selector: TextSelector,
) -> Result<runtime::Out, String> {
    let TextSelector { index_total: text_sel, value: selector } = text_selector;
    let owner = Owner { comp: ctx.comp_id.0, layer: layer.id.0, uid: prop.uid, time: ctx.time, text: text.to_string() };
    let (depth, cycle) = FRAMES.with(|f| {
        let f = f.borrow();
        (f.len(), f.iter().any(|fr| fr.owner.as_ref() == Some(&owner)))
    });
    if depth == 0 {
        budget_start();
    }
    if cycle {
        // Needs its own result: fails at once (the reader falls back to the keyframed value)
        // instead of nesting to `MAX_DEPTH` once per read on the way.
        return Err("Error: circular expression reference (the expression needs its own value)".into());
    }
    if depth >= MAX_DEPTH {
        return Err("Error: expressions reference each other too deeply (circular reference?)".into());
    }
    budget_left()?;
    let ctx = EvalCtx {
        project: ctx.project,
        comp_id: ctx.comp_id,
        comp: ctx.comp,
        time: ctx.time,
        expr: Some(host),
        footage: ctx.footage,
        property_overrides: ctx.property_overrides,
        media_overrides: ctx.media_overrides,
        reads: ctx.reads,
    };
    let comp = ctx.comp_id.0;
    let path = layer.props.path_of(prop.uid).unwrap_or_else(|| format!("@{}", prop.uid));
    let resolver = Resolver { ctx, own: Own { comp, layer, prop, path: path.clone() } };
    let current = value_resp(value, prop_dims(layer, prop));
    let begin = Begin {
        time: ctx.time.seconds(),
        value: &current,
        comp,
        layer: layer.id.0,
        path: &path,
        uid: prop.uid,
        index: ctx.comp.index_of(layer.id).unwrap_or(0) as f64,
        frame_duration: ctx.comp.frame_duration().seconds(),
        text_sel,
        selector,
        evaluation: runtime::EVALUATIONS.with(|e| {
            e.set(e.get().wrapping_add(1));
            f64::from(e.get())
        }),
    };
    // Answer the requests nearly every expression makes up front.
    let mut frame = Frame { owner: Some(owner), ..Frame::default() };
    for req in [Req::CompInfo { comp }, Req::LayerInfo { comp, layer: layer.id.0 }, Req::PropInfo { comp, layer: layer.id.0, path: path.clone() }] {
        let r = resolver.resolve(&req);
        frame.memo.insert(req, r);
    }
    FRAMES.with(|f| f.borrow_mut().push(frame));
    let _guard = FrameGuard;
    for _ in 0..MAX_PASSES {
        budget_left()?;
        RUNS.with(|r| r.set(r.get().saturating_add(1)));
        match runtime::run(text, &begin) {
            Run::Done(r) => return r,
            Run::Pending => {
                let misses = FRAMES.with(|f| f.borrow_mut().get_mut(depth).map(|fr| std::mem::take(&mut fr.misses)).unwrap_or_default());
                for m in misses {
                    // May evaluate other expressions (nested frames above ours).
                    let r = resolver.resolve(&m);
                    FRAMES.with(|f| {
                        let mut f = f.borrow_mut();
                        let Some(fr) = f.get_mut(depth) else { return };
                        if matches!(m, Req::Value { .. }) {
                            let key = m.any_time();
                            let again = fr.plain.contains_key(&key);
                            fr.plain.insert(key, if again { resolver.plain(&m) } else { None });
                        }
                        fr.memo.insert(m, r);
                    });
                }
            }
        }
    }
    Err("Error: expression needs too many property reads".into())
}

/// Evaluate `text` as if it were the expression on the property at `path` (e.g.
/// `transform/rotation`) of `layer` in `comp`, at comp time `t` seconds. Other properties'
/// expressions are evaluated too.
pub fn eval_standalone(project: &Project, comp: ItemId, layer: LayerId, path: &str, text: &str, t: f64) -> Result<Value, String> {
    let c = project.comp(comp).ok_or("no such comp")?;
    let l = c.layer(layer).ok_or("no such layer")?;
    let prop = l.props.prop(path).ok_or_else(|| format!("no property at {path}"))?;
    let ctx = EvalCtx::new(project, comp, c, Tick::from_seconds_f64(t));
    let value = prop.value_at(l.layer_time(ctx.time));
    evaluate(&Expressions, &ctx, l, prop, &value, text)
}

/// Evaluate the expression stored on the property at `path`, reporting errors (the renderer
/// silently falls back to the keyframed value instead).
pub fn eval_property(project: &Project, comp: ItemId, layer: LayerId, path: &str, t: f64) -> Result<Value, String> {
    let c = project.comp(comp).ok_or("no such comp")?;
    let l = c.layer(layer).ok_or("no such layer")?;
    let prop = l.props.prop(path).ok_or_else(|| format!("no property at {path}"))?;
    let ctx = EvalCtx::new(project, comp, c, Tick::from_seconds_f64(t));
    let value = prop.value_at(l.layer_time(ctx.time));
    match &prop.expr {
        Some(e) if prop.has_expression() => evaluate(&Expressions, &ctx, l, prop, &value, &e.text),
        _ => Ok(value),
    }
}

// Cache only the pure rewrite checks. Boa already caches parse results (including
// failures) and must compile again when its thread-local context is replaced.
fn checked_nesting(text: &str) -> Result<(), String> {
    thread_local! {
        static CHECKS: std::cell::RefCell<std::collections::HashMap<String, Result<(), String>>> = std::cell::RefCell::default();
    }
    // Bound retained source to 4 MiB per thread and avoid hashing oversized inputs.
    if text.len() > 16 * 1024 {
        return rewrite::check_nesting(text);
    }
    CHECKS.with_borrow_mut(|checks| {
        if let Some(result) = checks.get(text) {
            return result.clone();
        }
        let result = rewrite::check_nesting(text);
        if checks.len() >= 256 {
            checks.clear();
        }
        checks.insert(text.to_owned(), result.clone());
        result
    })
}

/// Syntax-check an expression (after the array-maths rewrite) without evaluating it.
pub fn check_syntax(text: &str) -> Result<(), String> {
    checked_nesting(text)?;
    runtime::check(text)
}

#[cfg(test)]
mod tests;
