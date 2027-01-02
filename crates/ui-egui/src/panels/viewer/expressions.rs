//! What expressions gave for the viewer's overlays, kept while it holds. The box, the handles and
//! the paths of a layer read its transform many times over, and every repaint reads it all again:
//! with many layers selected, the window stopped answering (#4416).

use std::collections::HashMap;
use std::ptr::{eq, from_ref};
use std::sync::{Arc, Mutex, PoisonError, Weak};

use effectcraft_engine::keyframe::Value;
use effectcraft_engine::project::{Layer, Project, Property};
use effectcraft_engine::render::{EvalCtx, ExprHost};

use crate::EffectcraftApp;
use crate::property_display::{is_small, memoizable};

/// The most results kept from one pass of the interface; what is read beyond them runs each time.
const MAX_KEPT: usize = 16 * 1024;

/// What the results hold for: the project (weak, so that a closed one isn't kept alive), which any
/// edit replaces, what runs its expressions, and what its frames depend on besides.
#[derive(Clone)]
struct Basis {
    project: Weak<Project>,
    host: Weak<dyn ExprHost>,
    stamps: u64,
}

impl Basis {
    fn same(&self, other: &Self) -> bool {
        Weak::ptr_eq(&self.project, &other.project) && Weak::ptr_eq(&self.host, &other.host) && self.stamps == other.stamps
    }
}

/// What was evaluated, and what of its context the expression can see.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Key {
    /// The addresses of the comp, the layer and the property. One that isn't the project's own,
    /// like the layer that a dialog previews, can have the same ids.
    place: [usize; 3],
    time: i64,
    footage: bool,
    /// The unit of an Expression Selector, and how many there are.
    unit: Option<(usize, usize)>,
}

struct Kept {
    /// The value that the expression was given.
    given: Value,
    result: Result<Value, String>,
}

#[derive(Default)]
struct Results {
    pass: u64,
    /// What this pass of the interface has read so far, and what the one before it read.
    now: HashMap<Key, Kept>,
    last: HashMap<Key, Kept>,
}

impl Results {
    /// At a new pass, forget what the last one didn't read.
    fn begin(&mut self, pass: u64) {
        if self.pass != pass {
            self.pass = pass;
            self.last = std::mem::take(&mut self.now);
        }
    }

    fn get(&mut self, key: &Key, given: &Value) -> Option<Result<Value, String>> {
        if self.now.len() < MAX_KEPT
            && let Some(kept) = self.last.remove(key)
        {
            self.now.insert(*key, kept);
        }
        let kept = self.now.get(key).or_else(|| self.last.get(key)).filter(|k| k.given == *given)?;
        Some(kept.result.clone())
    }

    fn keep(&mut self, key: Key, given: &Value, result: &Result<Value, String>) {
        if self.now.len() < MAX_KEPT && is_small(given) && memoizable(result) {
            self.now.insert(key, Kept { given: given.clone(), result: result.clone() });
        }
    }
}

/// The session's expressions for overlays of the project as it is now: each runs once for what it
/// can see, however often its value is read and drawn.
pub(super) fn overlay_expressions(app: &EffectcraftApp, ctx: &egui::Context) -> Option<Arc<dyn ExprHost>> {
    let host = app.session.expr.clone()?;
    let project = Arc::downgrade(&app.session.project);
    let basis = Basis { project: project.clone(), host: Arc::downgrade(&host), stamps: app.key_stamps() };
    let id = egui::Id::unique(("viewer-overlay-expressions", ctx.viewport_id()));
    let results = ctx.data_mut(|d| {
        let shown = d.get_temp_mut_or_default::<Option<(Basis, Arc<Mutex<Results>>)>>(id);
        let same = shown.take().filter(|(b, _)| b.same(&basis));
        shown.insert(same.unwrap_or_else(|| (basis, Arc::default()))).1.clone()
    });
    results.lock().unwrap_or_else(PoisonError::into_inner).begin(ctx.cumulative_pass_nr());
    Some(Arc::new(OverlayExpressions { host, project, results }))
}

struct OverlayExpressions {
    host: Arc<dyn ExprHost>,
    project: Weak<Project>,
    results: Arc<Mutex<Results>>,
}

impl OverlayExpressions {
    fn once(
        &self,
        ctx: &EvalCtx,
        (layer, prop): (&Layer, &Property),
        unit: Option<(usize, usize)>,
        given: &Value,
        run: impl FnOnce() -> Result<Value, String>,
    ) -> Result<Value, String> {
        let plain = ctx.property_overrides.is_empty() && ctx.media_overrides.is_empty() && ctx.reads.is_none();
        if !plain || !eq(self.project.as_ptr(), ctx.project) {
            return run();
        }
        let place = [from_ref(ctx.comp).addr(), from_ref(layer).addr(), from_ref(prop).addr()];
        let key = Key { place, time: ctx.time.0, footage: ctx.footage.is_some(), unit };
        let results = || self.results.lock().unwrap_or_else(PoisonError::into_inner);
        let kept = results().get(&key, given);
        kept.unwrap_or_else(|| {
            // Not under the lock: an expression reads other properties.
            let result = run();
            if is_own(ctx, layer, prop) {
                results().keep(key, given, &result);
            }
            result
        })
    }
}

/// Whether the property is the project's own: its address stays what it is as long as the project.
fn is_own(ctx: &EvalCtx, layer: &Layer, prop: &Property) -> bool {
    let comp = ctx.project.comp(ctx.comp_id).filter(|c| eq(*c, ctx.comp));
    let own = comp.and_then(|c| c.layer(layer.id)).filter(|l| eq(*l, layer)).and_then(|l| l.props.find(prop.uid));
    own.is_some_and(|p| eq(p, prop))
}

impl ExprHost for OverlayExpressions {
    fn eval(&self, ctx: &EvalCtx, layer: &Layer, prop: &Property, value: &Value) -> Result<Value, String> {
        self.once(ctx, (layer, prop), None, value, || self.host.eval(ctx, layer, prop, value))
    }

    fn eval_text_selector(&self, ctx: &EvalCtx, layer: &Layer, prop: &Property, index: usize, total: usize, selector: [f64; 3]) -> Result<[f64; 3], String> {
        let run = || self.host.eval_text_selector(ctx, layer, prop, index, total, selector).map(Value::Vec3);
        self.once(ctx, (layer, prop), Some((index, total)), &Value::Vec3(selector), run).map(|v| v.as_vec3())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use effectcraft_engine::project::{ItemId, LayerId};
    use effectcraft_engine::render::NoFootage;
    use effectcraft_engine::render::reads::ReadLog;
    use effectcraft_engine::time::Tick;
    use egui::{Pos2, Rect, vec2};
    use serde_json::json;

    /// The session's expressions, noting what is evaluated on this thread (the workers that
    /// render the frame evaluate too).
    struct Noted {
        host: Arc<dyn ExprHost>,
        ui: std::thread::ThreadId,
        ran: Arc<Mutex<Vec<(u64, i64, usize)>>>,
    }

    impl Noted {
        fn note(&self, prop: &Property, ctx: &EvalCtx, unit: usize) {
            if std::thread::current().id() == self.ui {
                self.ran.lock().unwrap().push((prop.uid, ctx.time.0, unit));
            }
        }
    }

    impl ExprHost for Noted {
        fn eval(&self, ctx: &EvalCtx, layer: &Layer, prop: &Property, value: &Value) -> Result<Value, String> {
            self.note(prop, ctx, 0);
            self.host.eval(ctx, layer, prop, value)
        }

        fn eval_text_selector(
            &self,
            ctx: &EvalCtx,
            layer: &Layer,
            prop: &Property,
            index: usize,
            total: usize,
            selector: [f64; 3],
        ) -> Result<[f64; 3], String> {
            self.note(prop, ctx, 1 + index);
            self.host.eval_text_selector(ctx, layer, prop, index, total, selector)
        }
    }

    /// A viewer with two views, whose selected layers, a 3D solid and a text with an Expression
    /// Selector, are driven by the Rotation of a null.
    struct Viewer {
        app: EffectcraftApp,
        ctx: egui::Context,
        solid: u64,
        control: u64,
        /// A null in another composition, and that composition's id.
        elsewhere: (u64, u64),
        ran: Arc<Mutex<Vec<(u64, i64, usize)>>>,
    }

    impl Viewer {
        fn new() -> Self {
            let mut s = effectcraft_host::session();
            let ran = Arc::new(Mutex::new(vec![]));
            s.expr = Some(Arc::new(Noted { host: s.expr.clone().unwrap(), ui: std::thread::current().id(), ran: ran.clone() }));
            let mut run = |id: &str, args: serde_json::Value| s.execute_checked(id, args).unwrap();
            let other = run("comp.new", json!({"name": "Other", "width": 64, "height": 36}))["comp"].as_u64().unwrap();
            let elsewhere = (run("layer.newNull", json!({}))["layer"].as_u64().unwrap(), other);
            run("comp.new", json!({"width": 640, "height": 360, "duration": 2}));
            let control = run("layer.newNull", json!({"name": "Control"}))["layer"].as_u64().unwrap();
            run("prop.setExpression", json!({"layer": control, "path": "transform/rotation", "expression": "time * 10"}));
            let solid = run("layer.newSolid", json!({"width": 80, "height": 80}))["layer"].as_u64().unwrap();
            run("layer.setSwitch", json!({"layers": [solid], "switch": "threeD", "value": true}));
            let text = run("layer.newText", json!({"text": "abc"}))["layer"].as_u64().unwrap();
            run("layer.addTextAnimator", json!({"layer": text, "property": "position"}));
            run("text.addSelector", json!({"layer": text, "kind": "expression"}));
            for layer in [solid, text] {
                let follow = "value + [thisComp.layer(\"Control\").transform.rotation, 0, 0]";
                run("prop.setExpression", json!({"layer": layer, "path": "transform/position", "expression": follow}));
            }
            run("layer.select", json!({"layers": [solid, text]}));
            run("view.layout", json!({"views": 2}));
            let ctx = egui::Context::default();
            crate::framework::install_headless(&ctx);
            Self { app: EffectcraftApp::new(s), ctx, solid, control, elsewhere, ran }
        }

        /// Draws the viewer once and gives what was evaluated for that.
        fn draw(&mut self) -> Vec<(u64, i64, usize)> {
            self.ran.lock().unwrap().clear();
            let rect = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0));
            let input = egui::RawInput { screen_rect: Some(rect), ..Default::default() };
            let mut output = self.ctx.run_ui(input, |ui| super::super::show(&mut self.app, ui, rect));
            output.textures_delta.clear();
            // What was drawn is what `find` gives from here on.
            self.app.auto.begin_frame();
            std::mem::take(&mut *self.ran.lock().unwrap())
        }

        /// Where the solid's anchor point is drawn, in comp pixels.
        fn anchor(&self) -> f64 {
            let find = |id: &str| f64::from(self.app.auto.find(id).unwrap().rect[0]);
            let zoom = f64::from(self.app.auto.find("viewer.comp").unwrap().rect[2]) / 640.0;
            (find(&format!("viewer.anchor.{}", self.solid)) + 6.0 - find("viewer.comp")) / zoom
        }
    }

    #[test]
    fn a_driven_value_is_worked_out_once_for_a_frame_and_not_again_for_a_repaint() {
        let mut viewer = Viewer::new();
        let ran = viewer.draw();
        let mut once = ran.clone();
        once.sort_unstable();
        once.dedup();
        assert!(once.len() >= 5, "both Positions and the three letters: {once:?}");
        assert_eq!(ran.len(), once.len(), "{ran:?}");
        assert_eq!(viewer.draw(), []);
    }

    #[test]
    fn the_overlays_follow_the_time_edits_elsewhere_and_reloaded_files() {
        let mut viewer = Viewer::new();
        viewer.draw();
        let start = viewer.anchor();
        viewer.app.session.set_time(Tick::from_seconds_f64(1.0));
        viewer.draw();
        assert!((viewer.anchor() - start - 10.0).abs() < 0.1, "{start} to {}", viewer.anchor());
        // An edit of another layer, and one that leaves the shown composition as it is.
        let read = "50 + comp(\"Other\").layer(1).transform.rotation";
        let (turned, other) = viewer.elsewhere;
        let edits = [
            ("prop.setExpression", json!({"layer": viewer.control, "path": "transform/rotation", "expression": read}), 50.0),
            ("prop.set", json!({"comp": other, "layer": turned, "path": "transform/rotation", "value": 20}), 70.0),
        ];
        for (command, args, moved) in edits {
            viewer.app.session.execute_checked(command, args).unwrap();
            viewer.draw();
            assert!((viewer.anchor() - start - moved).abs() < 0.1, "{command}: {start} to {}", viewer.anchor());
        }
        viewer.app.purges += 1;
        assert_ne!(viewer.draw(), [], "an expression can sample a file that was read again");
        let ran = viewer.ran.clone();
        viewer.app.session.expr = Some(Arc::new(Noted { host: viewer.app.session.expr.take().unwrap(), ui: std::thread::current().id(), ran }));
        assert_ne!(viewer.draw(), [], "something else runs the expressions");
    }

    /// Gives all that an expression can see.
    struct Sees;

    impl ExprHost for Sees {
        fn eval(&self, ctx: &EvalCtx, layer: &Layer, _: &Property, value: &Value) -> Result<Value, String> {
            let comp = ctx.project.comp(ctx.comp_id).map(|c| c.width);
            Ok(Value::Str(format!("{comp:?} {} {:?} {:?} {} {}", layer.name, value, ctx.time, ctx.footage.is_some(), ctx.reads.is_some())))
        }
    }

    #[test]
    fn a_result_is_given_only_for_what_the_expression_saw() {
        fn start(p: &Project, comp: ItemId) -> EvalCtx<'_> {
            EvalCtx::new(p, comp, p.comp(comp).unwrap(), Tick::ZERO)
        }
        let mut s = effectcraft_engine::Session::default();
        s.execute("comp.new", json!({"width": 64, "height": 36})).unwrap();
        let solid = LayerId(s.execute("layer.newSolid", json!({"name": "Own"})).unwrap()["layer"].as_u64().unwrap());
        s.expr = Some(Arc::new(Sees));
        let app = EffectcraftApp::new(s);
        let cid: ItemId = app.session.active_comp_id().unwrap();
        let own = &*app.session.project;
        // The same ids, as in a dialog's preview.
        let mut other = own.clone();
        other.comp_mut(cid).unwrap().width = 128;
        other.comp_mut(cid).unwrap().layer_mut(solid).unwrap().name = "Other".into();

        let host = overlay_expressions(&app, &egui::Context::default()).unwrap();
        let log = ReadLog::new();
        let now = start(own, cid);
        let contexts = [now, now.at(Tick(1)), EvalCtx { footage: Some(&NoFootage), ..now }, EvalCtx { reads: Some(&log), ..now }, start(&other, cid)];
        for (p, given) in [(own, 1.0), (own, 2.0), (&other, 2.0)] {
            let layer = p.comp(cid).unwrap().layer(solid).unwrap();
            let (prop, given) = (layer.props.prop("transform/rotation").unwrap(), Value::Scalar(given));
            for (i, ctx) in contexts.iter().chain(&contexts).enumerate() {
                assert_eq!(host.eval(ctx, layer, prop, &given), Sees.eval(ctx, layer, prop, &given), "context {i}, {} given {given:?}", layer.name);
            }
        }
        // A layer that isn't the project's, and one of another project, can change where it is.
        let mut draft = own.comp(cid).unwrap().layer(solid).unwrap().clone();
        for name in ["First", "Second"] {
            draft.name = name.into();
            other.comp_mut(cid).unwrap().layer_mut(solid).unwrap().name = name.into();
            for (ctx, layer) in [(now, &draft), (start(&other, cid), other.comp(cid).unwrap().layer(solid).unwrap())] {
                let (prop, given) = (layer.props.prop("transform/rotation").unwrap(), Value::Scalar(1.0));
                assert_eq!(host.eval(&ctx, layer, prop, &given), Sees.eval(&ctx, layer, prop, &given));
            }
        }
    }

    #[test]
    fn results_that_a_pass_did_not_read_are_forgotten() {
        let (key, one) = (Key { place: [1, 2, 3], time: 0, footage: false, unit: None }, Value::Scalar(1.0));
        let mut results = Results::default();
        results.begin(1);
        results.keep(key, &one, &Ok(one.clone()));
        for pass in 2..5 {
            results.begin(pass);
            assert!(results.get(&key, &one).is_some(), "pass {pass}");
        }
        results.begin(5);
        results.begin(6);
        assert!(results.now.is_empty() && results.last.is_empty());
    }
}
