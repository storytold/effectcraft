//! `Layer.sourceTime(t)`: the layer's source time at comp time `t`, through its start, stretch and
//! Time Remap, as the layer is drawn. Rigs call it on another layer (Karton:
//! `baseLayer.sourceRectAtTime(baseLayer.sourceTime(t))`); it was missing, so the call threw
//! "not a callable function" inside their `try` and the rig fell back to stored values.

use super::*;
use effectcraft_project::Property;

#[test]
fn source_time_follows_start_stretch_and_time_remap() {
    let mut f = fx();
    let (a, b) = (f.a, f.b);
    // A: starts at 2 s. B: stretched to 200 %.
    f.layer_mut(a).start_time = secs(2.0);
    f.layer_mut(b).stretch = 200.0;
    assert_close!(f.num("thisComp.layer('Title').sourceTime(5)", 0.0), 5.0);
    assert_close!(f.num("thisComp.layer('A').sourceTime(5)", 0.0), 3.0);
    assert_close!(f.num("thisComp.layer('B').sourceTime(4)", 0.0), 2.0);
    // The default time is the current time; a property's value counts as a time.
    assert_close!(f.num("thisComp.layer('Title').sourceTime()", 1.5), 1.5);
    assert_close!(f.num("thisComp.layer('Title').sourceTime(thisComp.layer('A').effect('Slider Control')('Slider'))", 0.0), 42.0);
    // Time Remap: its value at that time (keys 0 s → 10 s and 1 s → 0 s, a reversed second). Its
    // keys are in layer time, which B's 200 % stretch halves: comp 0.25 s is layer 0.125 s.
    let uid = f.p.next_id;
    f.p.next_id += 1;
    let mut tr = Property::new(uid, "timeRemap", "Time Remap", Value::Scalar(0.0));
    tr.keys = vec![Keyframe::new(Tick::ZERO, Value::Scalar(10.0)), Keyframe::new(secs(1.0), Value::Scalar(0.0))];
    f.layer_mut(b).props.children.insert(0, tr.into());
    assert_close!(f.num("thisComp.layer('B').sourceTime(0.25)", 0.0), 8.75);
    // Reversed: the time the layer names, not the tick earlier that picks its frame.
    f.layer_mut(a).stretch = -100.0;
    assert_eq!(f.num("thisComp.layer('A').sourceTime(1)", 0.0), 1.0);
}

/// A comp reached through a precomp layer's `source` carries the time that layer maps the
/// expression's time to, and `sourceTime()` without an argument starts from it (After Effects 26.3).
/// Comp "Inner" (10 s) holds solid "Child" starting at 1 s; "Main" holds "Inner" as "Precomp" (start
/// 0 s, 200 %), evaluated at 4 s.
#[test]
fn source_time_default_through_a_precomp_source_is_the_precomps_time() {
    let mut f = fx();
    let inner_comp = Comp::new(64, 32, FrameRate::FPS_24, secs(10.0));
    let inner = f.p.add_item("Inner", Label::Sandstone, None, ItemKind::Comp(inner_comp.clone().into()));
    let mut child = solid(&mut f.p, &inner_comp, "Child", [0.0, 1.0, 0.0], 64, 32);
    child.start_time = secs(1.0);
    f.p.comp_mut(inner).unwrap().layers.push(child);
    let main = f.p.comp(f.cid).unwrap().clone();
    let mut pre = build::layer(&mut f.p, &main, "Precomp", LayerSource::Comp { item: inner }, (64, 32), None);
    pre.stretch = 200.0;
    f.p.comp_mut(f.cid).unwrap().layers.push(pre);

    // The precomp layer itself: outer 4 s is inner 2 s.
    assert_close!(f.num("thisComp.layer('Precomp').sourceTime()", 4.0), 2.0);
    // Through `source`: the precomp's 2 s, then Child's start: 2 - 1.
    assert_close!(f.num("thisComp.layer('Precomp').source.layer('Child').sourceTime()", 4.0), 1.0);
    // An explicit time is used as given; a comp reached by name maps nothing.
    assert_close!(f.num("thisComp.layer('Precomp').source.layer('Child').sourceTime(time)", 4.0), 3.0);
    assert_close!(f.num("comp('Inner').layer('Child').sourceTime()", 4.0), 3.0);

    // Two levels: "Mid" holds "Inner" as "Deep" (200 %) and sits in Main as "Precomp2" (200 %), so
    // outer 4 s is Mid 2 s, Inner 1 s, and Child 1 - 1.
    let mid_comp = Comp::new(64, 32, FrameRate::FPS_24, secs(10.0));
    let mid = f.p.add_item("Mid", Label::Sandstone, None, ItemKind::Comp(mid_comp.clone().into()));
    let mut deep = build::layer(&mut f.p, &mid_comp, "Deep", LayerSource::Comp { item: inner }, (64, 32), None);
    deep.stretch = 200.0;
    f.p.comp_mut(mid).unwrap().layers.push(deep);
    let mut pre2 = build::layer(&mut f.p, &main, "Precomp2", LayerSource::Comp { item: mid }, (64, 32), None);
    pre2.stretch = 200.0;
    f.p.comp_mut(f.cid).unwrap().layers.push(pre2);
    assert_close!(f.num("thisComp.layer('Precomp2').source.layer('Deep').source.layer('Child').sourceTime()", 4.0), 0.0);
}

/// A parent reached through a precomp's `source` keeps the precomp's time too (After Effects 26.3).
/// Comp "Inner" (10 s) holds solid "Boss" (start 0.5 s) and solid "Child" (start 1 s) parented to
/// Boss; "Main" holds "Inner" as "Precomp" (start 0 s, 200 %), evaluated at 4 s.
#[test]
fn source_time_of_a_parent_through_a_precomp_source_is_the_precomps_time() {
    let mut f = fx();
    let inner_comp = Comp::new(64, 32, FrameRate::FPS_24, secs(10.0));
    let inner = f.p.add_item("Inner", Label::Sandstone, None, ItemKind::Comp(inner_comp.clone().into()));
    let mut boss = solid(&mut f.p, &inner_comp, "Boss", [1.0, 0.0, 0.0], 64, 32);
    boss.start_time = secs(0.5);
    let mut child = solid(&mut f.p, &inner_comp, "Child", [0.0, 1.0, 0.0], 64, 32);
    child.start_time = secs(1.0);
    child.parent = Some(boss.id);
    f.p.comp_mut(inner).unwrap().layers.push(boss);
    f.p.comp_mut(inner).unwrap().layers.push(child);
    let main = f.p.comp(f.cid).unwrap().clone();
    let mut pre = build::layer(&mut f.p, &main, "Precomp", LayerSource::Comp { item: inner }, (64, 32), None);
    pre.stretch = 200.0;
    f.p.comp_mut(f.cid).unwrap().layers.push(pre);

    assert_close!(f.num("thisComp.layer('Precomp').source.layer('Child').parent.sourceTime()", 4.0), 1.5);
    assert_close!(f.num("thisComp.layer('Precomp').source.layer('Boss').sourceTime()", 4.0), 1.5);
    assert_close!(f.num("comp('Inner').layer('Child').parent.sourceTime()", 4.0), 3.5);
}

/// Comp "Inner" (10 s) holds solid "Boss" (start 0.5 s) and solid "Child" (start 1 s) parented to
/// Boss; "Main" holds "Inner" as "Precomp" (start 0 s, 200 %), evaluated at 4 s. Returns the
/// precomp layer's id.
fn precomp_with_boss_and_child(f: &mut Fx) -> LayerId {
    let inner_comp = Comp::new(64, 32, FrameRate::FPS_24, secs(10.0));
    let inner = f.p.add_item("Inner", Label::Sandstone, None, ItemKind::Comp(inner_comp.clone().into()));
    let mut boss = solid(&mut f.p, &inner_comp, "Boss", [1.0, 0.0, 0.0], 64, 32);
    boss.start_time = secs(0.5);
    let mut child = solid(&mut f.p, &inner_comp, "Child", [0.0, 1.0, 0.0], 64, 32);
    child.start_time = secs(1.0);
    child.parent = Some(boss.id);
    f.p.comp_mut(inner).unwrap().layers.push(boss);
    f.p.comp_mut(inner).unwrap().layers.push(child);
    let main = f.p.comp(f.cid).unwrap().clone();
    let mut pre = build::layer(&mut f.p, &main, "Precomp", LayerSource::Comp { item: inner }, (64, 32), None);
    pre.stretch = 200.0;
    let id = pre.id;
    f.p.comp_mut(f.cid).unwrap().layers.push(pre);
    id
}

/// `containingComp` keeps the precomp's time like `layer()` and `parent` do.
#[test]
fn source_time_through_containing_comp_keeps_the_precomps_time() {
    let mut f = fx();
    precomp_with_boss_and_child(&mut f);
    assert_close!(f.num("thisComp.layer('Precomp').source.layer('Child').containingComp.layer('Boss').sourceTime()", 4.0), 1.5);
    // Not through `source`: nothing to carry.
    assert_close!(f.num("comp('Inner').layer('Child').containingComp.layer('Boss').sourceTime()", 4.0), 3.5);
}

/// A layer reached through a precomp's `source` is the same object for the whole evaluation,
/// whichever of `layer()`, `parent` and `containingComp` reaches it.
#[test]
fn layers_through_a_precomp_source_are_the_same_object() {
    let mut f = fx();
    precomp_with_boss_and_child(&mut f);
    let same = |text: &str| assert_close!(f.num(text, 4.0), 1.0);
    same("var s = thisComp.layer('Precomp').source; s.layer(1) === s.layer(1) ? 1 : 0");
    same("thisComp.layer('Precomp').source.layer('Boss') === thisComp.layer('Precomp').source.layer('Boss') ? 1 : 0");
    same("var s = thisComp.layer('Precomp').source; s.layer('Child').parent === s.layer('Boss') ? 1 : 0");
    same("var s = thisComp.layer('Precomp').source; s.layer('Child').containingComp.layer('Boss') === s.layer('Boss') ? 1 : 0");
}

/// A `source` that leads back to the expression's own comp gives that comp's own layers: there is no
/// precomp time to carry, since `time` is already this comp's.
#[test]
fn a_source_leading_back_to_the_own_comp_gives_its_own_layers() {
    let mut f = fx();
    let pre = precomp_with_boss_and_child(&mut f);
    let LayerSource::Comp { item: inner } = f.layer_mut(pre).source else { panic!("not a precomp") };
    let child = f.p.comp(inner).unwrap().layers.iter().find(|l| l.name == "Child").unwrap().id;
    let num = |text: &str| eval_standalone(&f.p, inner, child, ROT, text, 4.0).unwrap().as_f64();
    assert_close!(num("comp('Main').layer('Precomp').source.layer('Child') === thisLayer ? 1 : 0"), 1.0);
    assert_close!(num("comp('Main').layer('Precomp').source.layer('Boss') === thisComp.layer('Boss') ? 1 : 0"), 1.0);
    // Boss starts at 0.5 s: comp 4 s is its 3.5 s.
    assert_close!(num("comp('Main').layer('Precomp').source.layer('Boss').sourceTime()"), 3.5);
}

/// `posterizeTime` changes `time` within an evaluation, and a `source` read after it starts from the
/// new time, whether or not one was read before.
#[test]
fn a_source_read_after_posterize_time_starts_from_the_new_time() {
    let mut f = fx();
    precomp_with_boss_and_child(&mut f);
    // Comp 4.75 s is posterized to 4 s: inner 2 s, then Boss's start: 2 - 0.5.
    let text = "var s = thisComp.layer('Precomp').source; var old = s.layer('Boss'); posterizeTime(1); \
                thisComp.layer('Precomp').source.layer('Boss').sourceTime()";
    assert_close!(f.num(text, 4.75), 1.5);
    // The one read before keeps its time: inner 2.375 s - 0.5.
    let text = "var old = thisComp.layer('Precomp').source.layer('Boss'); posterizeTime(1); old.sourceTime()";
    assert_close!(f.num(text, 4.75), 1.875);
}

/// A layer an expression keeps for a later evaluation takes that evaluation's time.
#[test]
fn a_kept_source_layer_takes_the_later_evaluations_time() {
    let mut f = fx();
    precomp_with_boss_and_child(&mut f);
    assert_close!(f.num("keptBoss = thisComp.layer('Precomp').source.layer('Boss'); keptBoss.sourceTime()", 4.0), 1.5);
    assert_close!(f.num("keptBoss.sourceTime()", 6.0), 2.5);
}

/// The layers kept for a `source` route are bounded like the shared ones: past the bound they are
/// made again, and those kept before it stay.
#[test]
fn layers_kept_through_a_source_are_bounded() {
    let mut f = fx();
    precomp_with_boss_and_child(&mut f);
    let text = "var s = thisComp.layer('Precomp').source; var boss = s.layer('Boss');\n\
                for (var i = 0; i < 5000; i++) __layer(s.__c, 100000 + i, s.__st);\n\
                (boss === s.layer('Boss') ? 10 : 0) + (__layer(s.__c, 1e6, s.__st) === __layer(s.__c, 1e6, s.__st) ? 0 : 1)";
    assert_close!(f.num(text, 4.0), 11.0);
}

/// Reading `source` doesn't ask for the precomp's source time (nor run its Time Remap expression);
/// only `sourceTime()` does.
#[test]
fn reading_a_precomp_source_does_not_run_its_time_remap() {
    let runs = |f: &Fx, text: &str| {
        f.num(text, 4.0);
        crate::runtime::RUNS.with(|r| r.get())
    };
    let mut f = fx();
    let pre = precomp_with_boss_and_child(&mut f);
    let plain = runs(&f, "thisComp.layer('Precomp').source.width");
    let uid = f.p.next_id;
    f.p.next_id += 1;
    let mut tr = Property::new(uid, "timeRemap", "Time Remap", Value::Scalar(0.0));
    tr.expr = Some(Expression { text: "time".into(), enabled: true });
    f.layer_mut(pre).props.children.insert(0, tr.into());
    assert_eq!(runs(&f, "thisComp.layer('Precomp').source.width"), plain);
    // The time itself is still asked for, and runs the Time Remap expression.
    assert!(runs(&f, "thisComp.layer('Precomp').source.layer('Boss').sourceTime()") > plain);
    // Its "time" maps comp 4 s to inner 4 s (not the 2 s of the stretch), then Boss starts at 0.5 s.
    assert_close!(f.num("thisComp.layer('Precomp').source.layer('Boss').sourceTime()", 4.0), 3.5);
}

/// The unprefixed `sourceTime()` is the layer's own, like `sourceRectAtTime()`.
#[test]
fn source_time_has_an_unprefixed_shorthand() {
    let mut f = fx();
    let a = f.a;
    f.layer_mut(a).start_time = secs(2.0);
    assert_close!(f.num("sourceTime()", 5.0), 3.0);
    assert_close!(f.num("sourceTime(7)", 5.0), 5.0);
}

/// An expression may use `sourceTime` as its own variable, as it may `width` or `source`: that
/// shadows the shorthand for its own evaluation only.
#[test]
fn an_expressions_own_source_time_variable_shadows_the_shorthand_for_one_evaluation() {
    let mut f = fx();
    let a = f.a;
    f.layer_mut(a).start_time = secs(2.0);
    assert_close!(f.num("var sourceTime = 3; sourceTime * 2", 5.0), 6.0);
    assert_close!(f.num("sourceTime()", 5.0), 3.0);
    // Without `var`, and from a function.
    assert_close!(f.num("sourceTime = time - startTime; sourceTime * 2", 5.0), 6.0);
    assert_close!(f.num("sourceTime(7)", 5.0), 5.0);
}

/// A run again of the same evaluation (after a host answer was missing) is not a later evaluation:
/// a source layer kept by the expression starts from the time it was made at, as in the first run.
#[test]
fn a_retry_keeps_the_time_a_kept_source_layer_was_made_at() {
    let mut f = fx();
    precomp_with_boss_and_child(&mut f);
    // Made at comp 4.75 s (inner 2.375 s), then the time is posterized to 4 s; `valueAtTime` in
    // `posterizeTime` is a host request, so the script runs again, with `keptRetry` still set.
    let text = "if (typeof keptRetry === 'undefined') keptRetry = thisComp.layer('Precomp').source.layer('Boss'); \
                posterizeTime(1); keptRetry.sourceTime()";
    crate::runtime::RUNS.with(|r| r.set(0));
    assert_close!(f.num(text, 4.75), 1.875);
    assert!(crate::runtime::RUNS.with(|r| r.get()) > 1, "the script did not run again");
}
