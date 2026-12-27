//! The property panels' display clock and expression host, separate from live rendering.

use std::collections::BTreeMap;
use std::sync::{Arc, Weak};

use effectcraft_engine::keyframe::Value;
use effectcraft_engine::project::{ItemId, Layer, Project, Property};
use effectcraft_engine::render::{EvalCtx, ExprHost};
use effectcraft_engine::time::Tick;

use crate::EffectcraftApp;

fn cache_id() -> egui::Id {
    egui::Id::unique("preview-property-display")
}

pub(crate) fn forget(ctx: &egui::Context) {
    ctx.data_mut(|d| d.remove::<FrozenProperties>(cache_id()));
}

#[derive(Clone)]
struct SnapshotKey {
    // Weak references identify replacements without keeping a closed project/host alive.
    project: Weak<Project>,
    expr: Option<Weak<dyn ExprHost>>,
    comp: Option<ItemId>,
    revision: u64,
    prefs: u64,
    reloads: u64,
    preview: u64,
}

impl SnapshotKey {
    fn new(app: &EffectcraftApp) -> Self {
        Self {
            project: Arc::downgrade(&app.session.project),
            expr: app.session.expr.as_ref().map(Arc::downgrade),
            comp: app.session.active_comp_id(),
            revision: app.session.revision,
            prefs: app.session.prefs_revision,
            reloads: app.session.footage_reloads.load(std::sync::atomic::Ordering::Relaxed),
            preview: app.preview_ui_generation,
        }
    }

    fn same(&self, other: &Self) -> bool {
        let expr = match (&self.expr, &other.expr) {
            (Some(a), Some(b)) => Weak::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        expr && Weak::ptr_eq(&self.project, &other.project)
            && self.comp == other.comp
            && self.revision == other.revision
            && self.prefs == other.prefs
            && self.reloads == other.reloads
            && self.preview == other.preview
    }
}

type ValueKey = (u64, u64, u64, i64);

#[derive(Clone, Default)]
struct FrozenProperties {
    key: Option<SnapshotKey>,
    time: Tick,
    values: BTreeMap<ValueKey, Result<Value, String>>,
}

impl FrozenProperties {
    fn current(&self, key: &SnapshotKey) -> bool {
        self.key.as_ref().is_some_and(|k| k.same(key))
    }
}

// Keep this UI cache bounded even when a graph requests many sample times. Large path/text
// values still use the held clock, without retaining additional copies of project-sized data.
const MAX_VALUES: usize = 1024;
const MAX_VALUE_BYTES: usize = 8 * 1024;

struct SizeBudget(usize);

impl std::io::Write for SizeBudget {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if bytes.len() > self.0 {
            return Err(std::io::ErrorKind::WriteZero.into());
        }
        self.0 -= bytes.len();
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn memoizable(result: &Result<Value, String>) -> bool {
    match result {
        Ok(Value::Scalar(_) | Value::Vec2(_) | Value::Vec3(_) | Value::Color(_) | Value::Bool(_) | Value::Enum(_) | Value::Layer(_)) => true,
        // Count through a capped writer rather than allocating a serialized large value.
        Ok(v) => serde_json::to_writer(SizeBudget(MAX_VALUE_BYTES), v).is_ok(),
        Err(s) => s.len() <= MAX_VALUE_BYTES,
    }
}

struct CachedExpressions {
    inner: Arc<dyn ExprHost>,
    context: egui::Context,
    key: SnapshotKey,
}

impl ExprHost for CachedExpressions {
    fn eval(&self, ctx: &EvalCtx, layer: &Layer, prop: &Property, value: &Value) -> Result<Value, String> {
        // An expression may enter a renderer or another comp with per-instance overrides.
        // Those contexts must keep their normal evaluation and dependency logging.
        let same_project = std::ptr::eq(self.key.project.as_ptr(), ctx.project);
        let same_comp = ctx.project.comp(ctx.comp_id).is_some_and(|c| std::ptr::eq(c, ctx.comp));
        if !same_project
            || !same_comp
            || Some(ctx.comp_id) != self.key.comp
            || !ctx.property_overrides.is_empty()
            || !ctx.media_overrides.is_empty()
            || ctx.footage.is_some()
            || ctx.reads.is_some()
        {
            return self.inner.eval(ctx, layer, prop, value);
        }
        let key = (ctx.comp_id.0, layer.id.0, prop.uid, ctx.time.0);
        let cached = self.context.data_mut(|d| {
            let state = d.get_temp_mut_or_default::<FrozenProperties>(cache_id());
            if state.current(&self.key) { state.values.get(&key).cloned() } else { None }
        });
        if let Some(result) = cached {
            return result;
        }
        // Evaluate outside the data lock: expressions can evaluate other properties.
        let result = self.inner.eval(ctx, layer, prop, value);
        if memoizable(&result) {
            self.context.data_mut(|d| {
                let state = d.get_temp_mut_or_default::<FrozenProperties>(cache_id());
                if state.current(&self.key) && state.values.len() < MAX_VALUES {
                    state.values.insert(key, result.clone());
                }
            });
        }
        result
    }

    fn busy(&self) -> bool {
        self.inner.busy()
    }

    fn faults(&self) -> Option<u64> {
        self.inner.faults()
    }

    fn nesting(&self) -> usize {
        self.inner.nesting()
    }

    fn nesting_limit(&self) -> usize {
        self.inner.nesting_limit()
    }

    fn swap_deepest_nesting(&self, deepest: usize) -> usize {
        self.inner.swap_deepest_nesting(deepest)
    }

    fn eval_text_selector(&self, ctx: &EvalCtx, layer: &Layer, prop: &Property, index: usize, total: usize, selector: [f64; 3]) -> Result<[f64; 3], String> {
        self.inner.eval_text_selector(ctx, layer, prop, index, total, selector)
    }
}

fn active_control(ctx: &egui::Context, rect: egui::Rect) -> bool {
    let pointer = ctx.input(|i| {
        let editing = i.pointer.primary_down() || i.raw.events.iter().any(|e| matches!(e, egui::Event::MouseWheel { .. }));
        editing && i.pointer.interact_pos().or(i.pointer.hover_pos()).is_some_and(|p| rect.contains(p))
    });
    if pointer || ctx.dragged_id().and_then(|id| ctx.read_response(id)).is_some_and(|r| r.rect.intersects(rect)) {
        return true;
    }
    // Idle row focus must not defeat the preference; only editing keyboard/IME input does.
    // Focus navigation can already have consumed a key, so read the original events.
    let keyboard = ctx.input(|i| {
        i.raw.events.iter().any(|e| {
            matches!(e, egui::Event::Key { pressed: true, .. } | egui::Event::Text(_) | egui::Event::Paste(_) | egui::Event::Cut | egui::Event::Ime(_))
        })
    });
    keyboard && ctx.memory(|m| m.focused()).and_then(|id| ctx.read_response(id)).is_some_and(|r| r.rect.intersects(rect))
}

pub(crate) struct PropertyDisplay {
    pub time: Tick,
    host: Option<Arc<dyn ExprHost>>,
    frozen: Option<CachedExpressions>,
}

impl PropertyDisplay {
    pub fn new(app: &EffectcraftApp, ui: &egui::Ui, rect: egui::Rect, time: Tick) -> Self {
        let host = app.session.expr.clone();
        let ctx = ui.ctx();
        if !app.playback.playing || !app.session.prefs.previews.freeze_property_values_during_playback {
            forget(ctx);
            return Self { time, host, frozen: None };
        }
        // Interaction can just scroll or select: keep other panels' snapshot. An authored
        // edit changes SnapshotKey and refreshes the shared state when it is next read.
        if active_control(ctx, rect) {
            return Self { time, host, frozen: None };
        }
        let key = SnapshotKey::new(app);
        let time = ctx.data_mut(|d| {
            let state = d.get_temp_mut_or_default::<FrozenProperties>(cache_id());
            if !state.current(&key) {
                state.key = Some(key.clone());
                state.time = time;
                state.values.clear();
            }
            state.time
        });
        let frozen = host.as_ref().map(|inner| CachedExpressions { inner: inner.clone(), context: ctx.clone(), key });
        Self { time, host, frozen }
    }

    pub fn expr(&self) -> Option<&dyn ExprHost> {
        if let Some(host) = &self.frozen { Some(host) } else { self.host.as_deref() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use effectcraft_engine::keyframe::Value;
    use effectcraft_engine::project::{Layer, Property};
    use effectcraft_engine::render::EvalCtx;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Counted(Arc<AtomicUsize>);

    impl ExprHost for Counted {
        fn eval(&self, ctx: &EvalCtx, _: &Layer, _: &Property, value: &Value) -> Result<Value, String> {
            let call = self.0.fetch_add(1, Ordering::Relaxed) + 1;
            if let Value::Text(doc) = value {
                let mut doc = doc.clone();
                doc.text = format!("Evaluation {call}");
                Ok(Value::Text(doc))
            } else {
                Ok(Value::Scalar(ctx.time.seconds()))
            }
        }
    }

    fn fixture() -> (EffectcraftApp, Arc<AtomicUsize>) {
        let mut s = effectcraft_engine::Session::default();
        s.execute("comp.new", serde_json::json!({"name":"Preview", "width":8, "height":6, "frameRate":24, "duration":4})).unwrap();
        let layer = s.execute("layer.newSolid", serde_json::json!({"color":"#ff0000"})).unwrap()["layer"].as_u64().unwrap();
        s.execute("prop.setExpression", serde_json::json!({"layer":layer,"path":"transform/rotation","expression":"time","enabled":true})).unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        s.expr = Some(Arc::new(Counted(calls.clone())));
        let mut app = EffectcraftApp::new(s);
        app.session.prefs.previews.freeze_property_values_during_playback = true;
        app.playback.playing = true;
        (app, calls)
    }

    fn read(app: &EffectcraftApp, ctx: &egui::Context) -> f64 {
        read_value(app, ctx, "transform/rotation", None, Default::default(), false).as_f64()
    }

    fn read_value(app: &EffectcraftApp, ctx: &egui::Context, path: &str, at: Option<Tick>, input: egui::RawInput, focus: bool) -> Value {
        let mut result = None;
        ctx.run_ui(input, |ui| {
            if focus {
                let rect = egui::Rect::from_min_size(ui.max_rect().min, egui::vec2(80.0, 30.0));
                ui.interact(rect, egui::Id::unique("preview-property-editor-test"), egui::Sense::click_and_drag()).request_focus();
            }
            let display = PropertyDisplay::new(app, ui, ui.max_rect(), app.session.time());
            let comp = app.session.active_comp().unwrap();
            let layer = comp.layer(app.session.state.selected_layers[0]).unwrap();
            let prop = layer.props.prop(path).unwrap();
            let ectx = EvalCtx { expr: display.expr(), ..EvalCtx::new(&app.session.project, app.session.active_comp_id().unwrap(), comp, display.time) };
            result = Some(at.map_or(ectx, |time| ectx.at(time)).value(layer, prop));
        })
        .textures_delta
        .clear();
        result.unwrap()
    }

    #[test]
    fn preview_ui_active_controls_stay_live_without_idle_focus_disabling_freeze() {
        let (mut app, _) = fixture();
        let layer = app.session.state.selected_layers[0].0;
        let ctx = egui::Context::default();
        crate::framework::install_headless(&ctx);
        let read_input =
            |app: &EffectcraftApp, events| read_value(app, &ctx, "transform/rotation", None, egui::RawInput { events, ..Default::default() }, true).as_f64();
        assert_eq!(read_input(&app, vec![]), 0.0);
        app.session.set_time(Tick::from_seconds_f64(1.5));
        let pos = egui::pos2(20.0, 20.0);
        for pressed in [true, false] {
            let events = vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() },
            ];
            assert_eq!(read_input(&app, events), 1.5, "pointer edits get the live value");
            if pressed {
                app.session.execute("prop.set", serde_json::json!({"layer":layer,"path":"transform/opacity","value":50.0})).unwrap();
            }
        }
        assert_eq!(read_input(&app, vec![]), 1.5);
        app.session.set_time(Tick::from_seconds_f64(2.0));
        assert_eq!(read_input(&app, vec![]), 1.5, "idle focus does not keep updating");
        for pressed in [true, false] {
            let events = vec![egui::Event::Key { key: egui::Key::ArrowRight, physical_key: None, pressed, repeat: false, modifiers: Default::default() }];
            assert_eq!(read_input(&app, events), 2.0, "keyboard edits get the live value");
            if pressed {
                app.session.execute("prop.set", serde_json::json!({"layer":layer,"path":"transform/opacity","value":25.0})).unwrap();
            }
        }
        assert_eq!(read_input(&app, vec![]), 2.0);
        app.session.set_time(Tick::from_seconds_f64(2.5));
        assert_eq!(read_input(&app, vec![]), 2.0);
    }

    #[test]
    fn preview_ui_interaction_leaves_other_panels_held_in_either_draw_order() {
        for wheel in [true, false] {
            for order in [[0, 1], [1, 0]] {
                let (mut app, _) = fixture();
                let ctx = egui::Context::default();
                crate::framework::install_headless(&ctx);
                let rects = [
                    egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(200.0, 200.0)),
                    egui::Rect::from_min_size(egui::pos2(300.0, 0.0), egui::vec2(200.0, 200.0)),
                ];
                let draw = |app: &EffectcraftApp, events| {
                    let mut values = [f64::NAN; 2];
                    ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| {
                        for i in order {
                            ui.interact(rects[i], egui::Id::unique(("preview-panel-control", i)), egui::Sense::click_and_drag());
                            let display = PropertyDisplay::new(app, ui, rects[i], app.session.time());
                            let comp = app.session.active_comp().unwrap();
                            let layer = comp.layer(app.session.state.selected_layers[0]).unwrap();
                            let prop = layer.props.prop("transform/rotation").unwrap();
                            let ectx = EvalCtx {
                                expr: display.expr(),
                                ..EvalCtx::new(&app.session.project, app.session.active_comp_id().unwrap(), comp, display.time)
                            };
                            values[i] = ectx.value(layer, prop).as_f64();
                        }
                    })
                    .textures_delta
                    .clear();
                    values
                };
                assert_eq!(draw(&app, vec![]), [0.0, 0.0]);
                for frame in 0..3 {
                    let secs = f64::from(frame + 1);
                    app.session.set_time(Tick::from_seconds_f64(secs));
                    let pos = egui::pos2(40.0 + frame as f32 * 10.0, 40.0);
                    let mut events = vec![egui::Event::PointerMoved(pos)];
                    if wheel {
                        events.push(egui::Event::MouseWheel {
                            unit: egui::MouseWheelUnit::Point,
                            delta: egui::vec2(0.0, -12.0),
                            modifiers: Default::default(),
                            phase: egui::TouchPhase::Move,
                            source: egui::MouseWheelSource::Wheel,
                        });
                    } else if frame == 0 {
                        events.push(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() });
                    }
                    assert_eq!(draw(&app, events), [secs, 0.0], "only the interacted panel is live (wheel={wheel}, order={order:?})");
                }
                if !wheel {
                    draw(
                        &app,
                        vec![egui::Event::PointerButton {
                            pos: egui::pos2(60.0, 40.0),
                            button: egui::PointerButton::Primary,
                            pressed: false,
                            modifiers: Default::default(),
                        }],
                    );
                }
                assert_eq!(draw(&app, vec![]), [0.0, 0.0], "interaction alone does not replace the shared snapshot");
                let layer = app.session.state.selected_layers[0].0;
                app.session.execute("prop.set", serde_json::json!({"layer":layer,"path":"transform/opacity","value":50.0})).unwrap();
                assert_eq!(draw(&app, vec![]), [3.0, 3.0], "an authored edit refreshes every panel");
                app.session.set_time(Tick::from_seconds_f64(4.0));
                assert_eq!(draw(&app, vec![]), [3.0, 3.0]);
                let live = app.session.time().seconds();
                assert!(live > 3.0, "the playhead advanced beyond the held clock");
                app.playback.playing = false;
                assert_eq!(draw(&app, vec![]), [live; 2], "stop still clears the shared hold");
            }
        }
    }

    #[test]
    fn preview_ui_expression_samples_keep_distinct_times_and_rich_text_is_held() {
        let (mut app, calls) = fixture();
        let ctx = egui::Context::default();
        crate::framework::install_headless(&ctx);
        for secs in [0.5, 1.0, 0.5, 1.0] {
            let value = read_value(&app, &ctx, "transform/rotation", Some(Tick::from_seconds_f64(secs)), Default::default(), false);
            assert_eq!(value.as_f64(), secs, "graph/valueAtTime samples keep their own clock");
        }
        assert_eq!(calls.load(Ordering::Relaxed), 2, "each sample time is evaluated once");
        let layer = app.session.execute("layer.newText", serde_json::json!({"text":"Preview"})).unwrap()["layer"].as_u64().unwrap();
        app.session.execute("prop.setExpression", serde_json::json!({"layer":layer,"path":"text/sourceText","expression":"time","enabled":true})).unwrap();
        let first = read_value(&app, &ctx, "text/sourceText", None, Default::default(), false);
        app.session.set_time(Tick::from_seconds_f64(1.0));
        assert_eq!(read_value(&app, &ctx, "text/sourceText", None, Default::default(), false), first, "a non-time-based text result is held too");
        app.playback.playing = false;
        assert_ne!(read_value(&app, &ctx, "text/sourceText", None, Default::default(), false), first);
    }

    #[test]
    fn preview_ui_snapshots_do_not_keep_a_closed_project_alive() {
        let (mut app, _) = fixture();
        let ctx = egui::Context::default();
        crate::framework::install_headless(&ctx);
        let project = Arc::downgrade(&app.session.project);
        read(&app, &ctx);
        app.session.execute("file.closeProject", serde_json::json!({})).unwrap();
        app.handle_events(&ctx);
        assert!(project.upgrade().is_none(), "the display does not retain the closed project");
        assert!(ctx.data(|d| d.get_temp::<FrozenProperties>(cache_id())).is_none(), "the purge also drops cached display values");
    }

    #[test]
    fn preview_ui_values_hold_without_repeated_expressions_and_catch_up_on_stop() {
        let (mut app, calls) = fixture();
        let ctx = egui::Context::default();
        crate::framework::install_headless(&ctx);
        let first = read(&app, &ctx);
        let initial = calls.load(Ordering::Relaxed);
        assert!(initial > 0, "the display evaluated its expression");
        for secs in [0.5, 1.0, 1.5] {
            app.session.set_time(Tick::from_seconds_f64(secs));
            assert_eq!(read(&app, &ctx), first, "the displayed value is held");
        }
        assert_eq!(calls.load(Ordering::Relaxed), initial, "no more expression work during preview");
        app.playback.playing = false;
        assert_eq!(read(&app, &ctx), 1.5, "stopping catches up immediately");
        assert!(calls.load(Ordering::Relaxed) > initial);
    }

    #[test]
    fn preview_ui_live_opt_out_edits_and_new_previews_refresh_the_snapshot() {
        let (mut app, _) = fixture();
        let ctx = egui::Context::default();
        crate::framework::install_headless(&ctx);
        assert_eq!(read(&app, &ctx), 0.0);
        app.session.prefs.previews.freeze_property_values_during_playback = false;
        app.session.set_time(Tick::from_seconds_f64(0.5));
        assert_eq!(read(&app, &ctx), 0.5, "the opt-out stays live");
        app.session.prefs.previews.freeze_property_values_during_playback = true;
        app.session.set_time(Tick::from_seconds_f64(1.0));
        assert_eq!(read(&app, &ctx), 1.0);
        // Buffering/pacing can correct the wall clock without beginning another preview.
        app.playback.start_wall = 8.0;
        app.session.set_time(Tick::from_seconds_f64(1.5));
        assert_eq!(read(&app, &ctx), 1.0);
        let layer = app.session.state.selected_layers[0].0;
        app.session.execute("prop.set", serde_json::json!({"layer":layer,"path":"transform/opacity","value":50.0})).unwrap();
        assert_eq!(read(&app, &ctx), 1.5, "editing refreshes the held display");
        app.session.set_time(Tick::from_seconds_f64(2.0));
        app.session.execute("edit.undo", serde_json::json!({})).unwrap();
        assert_eq!(read(&app, &ctx), 2.0, "undo refreshes it too");
        app.session.set_time(Tick::from_seconds_f64(2.5));
        app.preview_ui_generation = app.preview_ui_generation.wrapping_add(1);
        assert_eq!(read(&app, &ctx), 2.5, "a new preview gets a fresh snapshot");
    }

    #[test]
    fn preview_ui_essential_graphics_holds_animated_readouts_until_stop() {
        let (mut app, _) = fixture();
        let layer = app.session.state.selected_layers[0].0;
        app.session.execute("prop.toggleAnimation", serde_json::json!({"layer":layer,"path":"transform/opacity"})).unwrap();
        app.session.set_time(Tick::from_seconds_f64(1.0));
        app.session.execute("prop.set", serde_json::json!({"layer":layer,"path":"transform/opacity","value":25.0})).unwrap();
        app.session.set_time(Tick::ZERO);
        let control = app.session.execute("essential.addProperty", serde_json::json!({"layer":layer,"path":"transform/opacity"})).unwrap()["controls"][0]
            .as_u64()
            .unwrap();
        let ctx = egui::Context::default();
        crate::framework::install_headless(&ctx);
        let shown = |app: &mut EffectcraftApp| {
            fn collect(shape: &egui::Shape, area: egui::Rect, out: &mut Vec<String>) {
                match shape {
                    egui::Shape::Text(t) if area.expand(1.0).contains_rect(t.visual_bounding_rect()) => out.push(t.galley.text().to_owned()),
                    egui::Shape::Vec(v) => v.iter().for_each(|s| collect(s, area, out)),
                    _ => {}
                }
            }
            let mut frame = ctx.run_ui(Default::default(), |ui| {
                app.auto.begin_frame();
                crate::panels::essential::show(app, ui, egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(900.0, 700.0)));
            });
            frame.textures_delta.clear();
            let field = app.auto.find(&format!("essential.control.{control}.value")).unwrap().rect;
            let area = egui::Rect::from_min_size(egui::pos2(field[0], field[1]), egui::vec2(field[2], field[3]));
            let mut texts = vec![];
            frame.shapes.iter().for_each(|s| collect(&s.shape, area, &mut texts));
            texts
        };
        shown(&mut app); // settle the value field's sizing pass
        let first = shown(&mut app);
        assert!(first.iter().any(|s| s.chars().any(|c| c.is_ascii_digit())), "the animated value is visible: {first:?}");
        app.session.set_time(Tick::from_seconds_f64(1.0));
        assert_eq!(shown(&mut app), first, "the template's readout is held");
        app.playback.playing = false;
        assert_ne!(shown(&mut app), first, "stopping catches up to the animated value");
    }

    #[test]
    fn preview_ui_key_navigators_follow_the_playhead_while_values_are_held() {
        fn painted(shape: &egui::Shape, area: egui::Rect, texts: &mut Vec<String>) -> bool {
            match shape {
                egui::Shape::Path(path) => path.fill != egui::Color32::TRANSPARENT && path.points.iter().all(|p| area.contains(*p)),
                egui::Shape::Text(text) if area.expand(1.0).contains_rect(text.visual_bounding_rect()) => {
                    texts.push(text.galley.text().to_owned());
                    false
                }
                egui::Shape::Vec(shapes) => {
                    let mut found = false;
                    for shape in shapes {
                        found |= painted(shape, area, texts);
                    }
                    found
                }
                _ => false,
            }
        }
        let mut failures = Vec::new();
        for panel in [crate::dock::PanelKind::Properties, crate::dock::PanelKind::EffectControls] {
            for freeze in [true, false] {
                let (mut app, _) = fixture();
                app.session.prefs.previews.freeze_property_values_during_playback = freeze;
                let layer = app.session.state.selected_layers[0].0;
                let prop = if panel == crate::dock::PanelKind::Properties {
                    app.session.active_comp().unwrap().layers[0].props.prop("transform/rotation").unwrap().uid
                } else {
                    let fx = app.session.execute("effect.apply", serde_json::json!({"layer":layer,"effect":"Two-Point Bend"})).unwrap()["effects"][0]
                        .as_u64()
                        .unwrap();
                    let prop = app.session.active_comp().unwrap().layers[0].props.find_group(fx).unwrap().get("bend").unwrap().uid;
                    app.session.execute("prop.setExpression", serde_json::json!({"layer":layer,"prop":prop,"expression":"time","enabled":true})).unwrap();
                    prop
                };
                app.session.execute("prop.toggleAnimation", serde_json::json!({"layer":layer,"prop":prop})).unwrap();
                app.session.set_time(Tick::from_seconds_f64(2.0));
                app.session.execute("prop.set", serde_json::json!({"layer":layer,"prop":prop,"value":45.0})).unwrap();
                app.session.set_time(Tick::ZERO);
                let prefix = if panel == crate::dock::PanelKind::Properties { "properties" } else { "effectControls" };
                let ctx = egui::Context::default();
                crate::framework::install_headless(&ctx);
                let draw = |app: &mut EffectcraftApp, input| {
                    let mut frame = ctx.run_ui(input, |ui| {
                        app.auto.begin_frame();
                        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1200.0, 800.0));
                        match panel {
                            crate::dock::PanelKind::Properties => crate::panels::properties::show(app, ui, rect),
                            _ => crate::panels::effect_controls::show(app, ui, rect),
                        }
                    });
                    frame.textures_delta.clear();
                    let area = |suffix| {
                        let r = app.auto.find(&format!("{prefix}.prop.{prop}.{suffix}")).unwrap().rect;
                        egui::Rect::from_min_size(egui::pos2(r[0], r[1]), egui::vec2(r[2], r[3]))
                    };
                    let (key, value) = (area("keyKey"), area("value"));
                    let mut texts = Vec::new();
                    let mut filled = false;
                    for shape in &frame.shapes {
                        filled |= painted(&shape.shape, key, &mut Vec::new());
                        painted(&shape.shape, value, &mut texts);
                    }
                    (filled, texts, key.center())
                };
                draw(&mut app, Default::default());
                let (filled, held, _) = draw(&mut app, Default::default());
                assert!(filled && !held.is_empty(), "{panel:?}: key and value are visible");
                app.session.set_time(Tick::from_seconds_f64(1.0));
                let (filled, shown, _) = draw(&mut app, Default::default());
                if filled {
                    failures.push(format!("{panel:?}, freeze={freeze}: no key at the live playhead"));
                }
                assert_eq!(shown == held, freeze, "{panel:?}: only the opted-in readout stays held");
                app.session.set_time(Tick::from_seconds_f64(2.0));
                assert!(draw(&mut app, Default::default()).0, "{panel:?}: the next live key is filled");
                app.session.set_time(Tick::from_seconds_f64(1.0));
                let (_, _, at) = draw(&mut app, Default::default());
                for pressed in [true, false] {
                    draw(
                        &mut app,
                        egui::RawInput {
                            events: vec![
                                egui::Event::PointerMoved(at),
                                egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() },
                            ],
                            ..Default::default()
                        },
                    );
                }
                let comp = app.session.active_comp().unwrap();
                let layer = &comp.layers[0];
                let keys = &layer.props.find(prop).unwrap().keys;
                assert_eq!(keys.len(), 3, "{panel:?}: the hollow diamond adds at the live playhead");
                assert!(keys.iter().any(|key| layer.comp_time(key.time) == Tick::from_seconds_f64(1.0)));
            }
        }
        assert!(failures.is_empty(), "{failures:#?}");
    }

    #[test]
    fn preview_ui_property_panels_do_not_repeat_expression_work() {
        for panel in [crate::dock::PanelKind::Properties, crate::dock::PanelKind::Timeline, crate::dock::PanelKind::EffectControls] {
            let (mut app, calls) = fixture();
            let layer = app.session.state.selected_layers[0].0;
            let fx = app.session.execute("effect.apply", serde_json::json!({"layer":layer,"effect":"Two-Point Bend"})).unwrap()["effects"][0].as_u64().unwrap();
            let prop = app.session.active_comp().unwrap().layers[0].props.find_group(fx).unwrap().get("bend").unwrap().uid;
            app.session.execute("prop.setExpression", serde_json::json!({"layer":layer,"prop":prop,"expression":"time","enabled":true})).unwrap();
            app.ui.timeline.open_layers.insert(layer);
            app.ui.timeline.layer_reveal.insert(layer, vec!["rotation".into()]);
            let ctx = egui::Context::default();
            crate::framework::install_headless(&ctx);
            let draw = |app: &mut EffectcraftApp| {
                ctx.run_ui(Default::default(), |ui| {
                    app.auto.begin_frame();
                    let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1200.0, 800.0));
                    match panel {
                        crate::dock::PanelKind::Properties => crate::panels::properties::show(app, ui, rect),
                        crate::dock::PanelKind::Timeline => crate::panels::timeline::show(app, ui, rect),
                        _ => crate::panels::effect_controls::show(app, ui, rect),
                    }
                })
                .textures_delta
                .clear();
            };
            draw(&mut app);
            let first = calls.load(Ordering::Relaxed);
            assert!(first > 0, "{panel:?}: the visible expression was evaluated");
            for secs in [0.5, 1.0, 1.5] {
                app.session.set_time(Tick::from_seconds_f64(secs));
                draw(&mut app);
            }
            assert_eq!(calls.load(Ordering::Relaxed), first, "{panel:?}: repeated UI passes do not evaluate the same expression again");
            app.playback.playing = false;
            draw(&mut app);
            assert!(calls.load(Ordering::Relaxed) > first, "{panel:?}: stopping refreshes the panel");
        }
    }

    fn preview_ui_edit_fixture(effect: &str, key: &str, start: serde_json::Value, end: serde_json::Value) -> (EffectcraftApp, u64) {
        let (mut app, _) = fixture();
        let layer = app.session.state.selected_layers[0].0;
        let fx = app.session.execute("effect.apply", serde_json::json!({"layer":layer,"effect":effect})).unwrap()["effects"][0].as_u64().unwrap();
        let prop = app.session.active_comp().unwrap().layers[0].props.find_group(fx).unwrap().get(key).unwrap().uid;
        app.session.execute("prop.set", serde_json::json!({"layer":layer,"prop":prop,"value":start})).unwrap();
        app.session.execute("prop.toggleAnimation", serde_json::json!({"layer":layer,"prop":prop})).unwrap();
        app.session.set_time(Tick::from_seconds_f64(2.0));
        app.session.execute("prop.set", serde_json::json!({"layer":layer,"prop":prop,"value":end})).unwrap();
        app.session.set_time(Tick::ZERO);
        (app, prop)
    }

    fn preview_ui_draw_editor(app: &mut EffectcraftApp, ctx: &egui::Context, events: Vec<egui::Event>) -> Vec<egui::epaint::ClippedShape> {
        let mut frame = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| {
            app.auto.begin_frame();
            crate::panels::effect_controls::show(app, ui, egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(260.0, 700.0)));
            let _ = ui.put(egui::Rect::from_min_size(egui::pos2(650.0, 600.0), egui::vec2(100.0, 30.0)), egui::Button::new("Outside"));
        });
        frame.textures_delta.clear();
        frame.shapes
    }

    fn preview_ui_editor_rect(app: &EffectcraftApp, prop: u64) -> egui::Rect {
        let r = app.auto.find(&format!("effectControls.prop.{prop}.value")).unwrap().rect;
        egui::Rect::from_min_size(egui::pos2(r[0], r[1]), egui::vec2(r[2], r[3]))
    }

    fn preview_ui_editor_pointer(pos: egui::Pos2, pressed: bool) -> Vec<egui::Event> {
        vec![egui::Event::PointerMoved(pos), egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() }]
    }

    fn preview_ui_editor_live_value(app: &EffectcraftApp, prop: u64) -> Value {
        let comp = app.session.active_comp().unwrap();
        let layer = &comp.layers[0];
        EvalCtx::new(&app.session.project, app.session.active_comp_id().unwrap(), comp, app.session.time()).value(layer, layer.props.find(prop).unwrap())
    }

    #[test]
    fn preview_ui_popup_color_edits_preserve_the_other_live_channels_outside_the_panel() {
        let (mut app, prop) = preview_ui_edit_fixture("Fill", "color", serde_json::json!([0.1, 0.2, 0.3, 1.0]), serde_json::json!([0.6, 0.4, 0.8, 1.0]));
        let ctx = egui::Context::default();
        crate::framework::install_headless(&ctx);
        preview_ui_draw_editor(&mut app, &ctx, vec![]);
        preview_ui_draw_editor(&mut app, &ctx, vec![]);
        let swatch = preview_ui_editor_rect(&app, prop).center();
        // G makes the actual popup slider edit only green; red and blue must come from the live color.
        ctx.data_mut(|data| data.insert_temp(egui::Id::unique("color-picker-channel"), 4usize));
        for pressed in [true, false] {
            preview_ui_draw_editor(&mut app, &ctx, preview_ui_editor_pointer(swatch, pressed));
        }
        app.session.set_time(Tick::from_seconds_f64(2.0));
        let mut shapes = Vec::new();
        for _ in 0..3 {
            shapes = preview_ui_draw_editor(&mut app, &ctx, vec![]);
        }
        fn slider(shape: &egui::Shape) -> Option<egui::Rect> {
            match shape {
                egui::Shape::Mesh(mesh) => {
                    let mut bounds = egui::Rect::NOTHING;
                    for vertex in &mesh.vertices {
                        bounds.extend_with(vertex.pos);
                    }
                    (bounds.width() > 8.0 && bounds.width() < 24.0 && bounds.height() > 180.0).then_some(bounds)
                }
                egui::Shape::Vec(shapes) => shapes.iter().find_map(slider),
                _ => None,
            }
        }
        let bar = shapes.iter().find_map(|shape| slider(&shape.shape)).expect("the actual color popup slider is painted");
        let at = egui::pos2(bar.center().x, bar.top() + bar.height() * 0.25);
        assert!(at.x > 260.0, "the picker interaction is outside Effect Controls");
        for pressed in [true, false] {
            preview_ui_draw_editor(&mut app, &ctx, preview_ui_editor_pointer(at, pressed));
        }
        let Value::Color(value) = preview_ui_editor_live_value(&app, prop) else { panic!("color property") };
        assert!((value[1] - 0.75).abs() < 0.02, "the popup changed green: {value:?}");
        assert!((value[0] - 0.6).abs() < 0.01 && (value[2] - 0.8).abs() < 0.01, "unedited channels keep their live values: {value:?}");
    }

    #[test]
    fn preview_ui_text_commits_compare_with_the_live_value_when_focus_leaves_the_panel() {
        let (mut app, prop) = preview_ui_edit_fixture("Basic Text", "text", serde_json::json!("A"), serde_json::json!("B"));
        let ctx = egui::Context::default();
        crate::framework::install_headless(&ctx);
        preview_ui_draw_editor(&mut app, &ctx, vec![]);
        preview_ui_draw_editor(&mut app, &ctx, vec![]);
        let at = preview_ui_editor_rect(&app, prop).center();
        for pressed in [true, false] {
            preview_ui_draw_editor(&mut app, &ctx, preview_ui_editor_pointer(at, pressed));
        }
        app.session.set_time(Tick::from_seconds_f64(2.0));
        preview_ui_draw_editor(&mut app, &ctx, vec![]);
        preview_ui_draw_editor(
            &mut app,
            &ctx,
            vec![
                egui::Event::Key { key: egui::Key::A, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::COMMAND },
                egui::Event::Text("A".into()),
            ],
        );
        assert_eq!(
            ctx.data(|data| data.get_temp::<String>(egui::Id::unique(("ec-text", prop)))).as_deref(),
            Some("A"),
            "the actual focused editor holds the requested text"
        );
        let outside = egui::pos2(680.0, 615.0);
        for pressed in [true, false] {
            preview_ui_draw_editor(&mut app, &ctx, preview_ui_editor_pointer(outside, pressed));
        }
        assert_eq!(preview_ui_editor_live_value(&app, prop), Value::Str("A".into()), "the lost-focus commit must not compare with the held A");
    }
    #[test]
    fn preview_ui_unedited_accessibility_focus_and_blur_preserve_live_text() {
        let (mut app, prop) = preview_ui_edit_fixture("Basic Text", "text", serde_json::json!("A"), serde_json::json!("B"));
        let ctx = egui::Context::default();
        crate::framework::install_headless(&ctx);
        ctx.enable_accesskit();
        preview_ui_draw_editor(&mut app, &ctx, vec![]);
        preview_ui_draw_editor(&mut app, &ctx, vec![]);
        // Discover the actual text widget's stable id through its normal pointer focus at the held time.
        let at = preview_ui_editor_rect(&app, prop).center();
        for pressed in [true, false] {
            preview_ui_draw_editor(&mut app, &ctx, preview_ui_editor_pointer(at, pressed));
        }
        let field = ctx.memory(|memory| memory.focused()).expect("the actual text editor has focus");
        let outside = egui::pos2(680.0, 615.0);
        for pressed in [true, false] {
            preview_ui_draw_editor(&mut app, &ctx, preview_ui_editor_pointer(outside, pressed));
        }
        app.session.set_time(Tick::from_seconds_f64(2.0));
        preview_ui_draw_editor(&mut app, &ctx, vec![]);
        preview_ui_draw_editor(
            &mut app,
            &ctx,
            vec![egui::Event::AccessKitActionRequest(egui::accesskit::ActionRequest {
                action: egui::accesskit::Action::Focus,
                target_node: field.accesskit_id(),
                target_tree: egui::accesskit::TreeId::ROOT,
                data: None,
            })],
        );
        assert_eq!(ctx.memory(|memory| memory.focused()), Some(field), "the assistive focus request reaches the real editor");
        assert_eq!(
            ctx.data(|data| data.get_temp::<String>(egui::Id::unique(("ec-text", prop)))).as_deref(),
            Some("A"),
            "focus alone keeps the frozen display while the live value is B"
        );
        let before = app.session.project.clone();
        for pressed in [true, false] {
            preview_ui_draw_editor(&mut app, &ctx, preview_ui_editor_pointer(outside, pressed));
        }
        assert_eq!(preview_ui_editor_live_value(&app, prop), Value::Str("B".into()), "leaving an unedited held value must not author it over the live value");
        assert!(std::sync::Arc::ptr_eq(&before, &app.session.project), "focus and blur without editing do not author a project change");
    }
}
