//! A command does the same in a composition whether that one is active or `comp` names it, and what
//! it selects is selected there. The composition that is active stays as it was.

use effectcraft_project::{ItemId, LayerId, Uid};
use serde_json::{Value, json};

use super::timeline;
use crate::{CompSelection, KeyRef, Session, VertexRef};

const TRIANGLE: [[f64; 2]; 3] = [[10.0, 10.0], [50.0, 10.0], [30.0, 40.0]];

/// Composition `main` holds the layers B, A and Shape, top first. `other` is active and holds X.
/// In both, the selection has a layer with an effect or a mask, a property and a key.
struct Fixture {
    s: Session,
    main: ItemId,
    a: LayerId,
    other: ItemId,
}

fn run(s: &mut Session, command: &str, params: Value) -> Value {
    s.execute_checked(command, params).unwrap_or_else(|e| panic!("{command}: {e}"))
}

fn new_comp(s: &mut Session, name: &str) -> ItemId {
    ItemId(run(s, "comp.new", json!({"name": name, "width": 64, "height": 64, "frameRate": 10, "duration": 4}))["comp"].as_u64().unwrap())
}

fn new_solid(s: &mut Session, name: &str) -> LayerId {
    LayerId(run(s, "layer.newSolid", json!({"name": name}))["layer"].as_u64().unwrap())
}

/// Select `on` of the active composition with `prop` and a key of its opacity.
fn select(s: &mut Session, on: LayerId, prop: Uid) {
    run(s, "prop.addKey", json!({"layer": on.0, "path": "transform/opacity", "time": 0, "value": 50}));
    let opacity = timeline::prop(s, on.0, "transform/opacity");
    let key = KeyRef { layer: on, prop: opacity.uid, time: opacity.keys[0].time };
    s.state.selected_layers = vec![on];
    s.state.selected_props = vec![(on, prop)];
    s.state.selected_keys = vec![key];
}

fn fixture() -> Fixture {
    let mut s = Session::default();
    let main = new_comp(&mut s, "Main");
    run(&mut s, "layer.newShape", json!({"name": "Shape"}));
    let a = new_solid(&mut s, "A");
    let blur = run(&mut s, "effect.apply", json!({"layers": [a.0], "effect": "Gaussian Blur"}))["effects"][0].as_u64().unwrap();
    run(&mut s, "effect.copy", json!({"layer": a.0, "effect": blur}));
    run(&mut s, "effect.apply", json!({"layers": [a.0], "effect": "Tint"}));
    new_solid(&mut s, "B");
    run(&mut s, "view.set3DView", json!({"view": "Custom View 1"}));
    select(&mut s, a, blur);
    let other = new_comp(&mut s, "Other");
    let x = new_solid(&mut s, "X");
    let mask = run(&mut s, "mask.new", json!({"layer": x.0, "vertices": TRIANGLE, "closed": true}))["mask"].as_u64().unwrap();
    select(&mut s, x, mask);
    s.state.selected_vertices = vec![VertexRef { layer: x, mask, index: 1 }];
    Fixture { s, main, a, other }
}

/// The selection of the active composition.
fn live(s: &Session) -> CompSelection {
    CompSelection {
        layers: s.state.selected_layers.clone(),
        props: s.state.selected_props.clone(),
        keys: s.state.selected_keys.clone(),
        vertices: s.state.selected_vertices.clone(),
        current_track: s.state.current_track,
    }
}

/// The layers of `comp`, top first, each with its effects in order.
fn stack(s: &Session, comp: ItemId) -> Vec<(LayerId, Vec<Uid>)> {
    let effects = |l: &effectcraft_project::Layer| l.effects().map(|fx| fx.groups().map(|g| g.uid).collect()).unwrap_or_default();
    s.project.comp(comp).unwrap().layers.iter().map(|l| (l.id, effects(l))).collect()
}

/// `command` named `Main` while `Other` is active: it does there what it does while `Main` is
/// active, the place of what it makes and the selection included, and leaves `Other`'s selection.
fn acts_as_in_the_active_comp(fixture: impl Fn() -> Fixture, command: &str, params: Value) {
    let mut expected = fixture();
    expected.s.open_comp(expected.main);
    let before = live(&expected.s);
    let reply = run(&mut expected.s, command, params.clone());
    let selected = live(&expected.s);
    assert_ne!(selected, before, "{command}: selects what it made");

    let Fixture { mut s, main, other, .. } = fixture();
    let untouched = live(&s);
    let mut named = params;
    named["comp"] = json!(main.0);
    assert_eq!(run(&mut s, command, named), reply, "{command}");
    assert_eq!(stack(&s, main), stack(&expected.s, main), "{command}: the place of what it made");
    assert_eq!(s.active_comp_id(), Some(other), "{command}: opens nothing");
    assert_eq!(live(&s), untouched, "{command}: the active composition's selection");
    assert_eq!(s.state.comp_selections.get(&main), Some(&selected), "{command}: the selection of the composition it named");
    s.open_comp(main);
    assert_eq!(live(&s), selected, "{command}: shown when that composition is opened");
    s.open_comp(other);
    assert_eq!(live(&s), untouched, "{command}: and the other one's is still there");
}

#[test]
fn what_a_command_makes_is_selected_in_the_composition_it_names() {
    let Fixture { s, other, .. } = fixture();
    let solid = s.project.comp(other).unwrap().layers[0].source.item().unwrap().0;
    for (command, params) in [
        ("layer.newText", json!({"text": "hello"})),
        ("layer.newSolid", json!({})),
        ("layer.newNull", json!({})),
        ("layer.newShape", json!({"kind": "rect"})),
        ("layer.newAdjustment", json!({})),
        ("layer.newLight", json!({})),
        ("layer.newCamera", json!({})),
        ("layer.newPrimitive", json!({"kind": "cube"})),
        ("layer.addItem", json!({"item": solid})),
        ("layer.addItem", json!({"item": solid, "index": 3})),
        ("edit.pasteSvg", json!({"svg": "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"9\" height=\"9\"><rect width=\"9\" height=\"9\"/></svg>"})),
        ("camera.fromView", json!({})),
        ("camera.stereoRig", json!({})),
        ("shape.newShape", json!({"kind": "star"})),
        ("shape.newShape", json!({"kind": "star", "layer": "Shape"})),
        ("shape.newPath", json!({"vertices": TRIANGLE})),
        ("shape.newPath", json!({"vertices": TRIANGLE, "layer": "Shape"})),
        ("edit.duplicate", json!({"layers": ["B"]})),
        ("effect.apply", json!({"layers": ["A", "B"], "effect": "Gaussian Blur"})),
        ("effect.duplicate", json!({"layer": "A", "effect": 2})),
        ("effect.paste", json!({"layers": ["A", "B"]})),
    ] {
        acts_as_in_the_active_comp(fixture, command, params);
    }
    let with_a_layer_copied = || {
        let mut f = fixture();
        run(&mut f.s, "edit.copy", json!({"comp": "Main", "layers": ["B"]}));
        f
    };
    acts_as_in_the_active_comp(with_a_layer_copied, "edit.paste", json!({}));
}

/// The layer or effect made first is the one the next command takes when it names none.
#[test]
fn a_command_that_names_only_the_composition_takes_what_was_made_there() {
    let steps: &[&[(&str, Value)]] = &[
        &[("layer.newText", json!({})), ("layer.rename", json!({"name": "Title"}))],
        &[("layer.newSolid", json!({})), ("effect.apply", json!({"effect": "Gaussian Blur"}))],
        &[("layer.newShape", json!({})), ("shape.newShape", json!({}))],
        &[("shape.newPath", json!({"vertices": TRIANGLE})), ("paths.nullsFollowPoints", json!({}))],
        &[("layer.newSolid", json!({})), ("puppet.addPin", json!({"position": [5, 5]})), ("paths.nullsFollowPoints", json!({}))],
        // The instance made last, not the layer's first.
        &[
            ("effect.apply", json!({"layers": ["A"], "effect": "Roto Brush & Refine Edge"})),
            ("effect.apply", json!({"layers": ["A"], "effect": "Roto Brush & Refine Edge"})),
            ("roto.clearStrokes", json!({})),
        ],
        // What is selected in the active composition (a key, a mask and a point of it) stays there.
        &[("layer.newText", json!({})), ("edit.clear", json!({}))],
        &[("layer.newText", json!({})), ("edit.cut", json!({})), ("edit.paste", json!({}))],
        // The effect made last goes, not the layer it is on.
        &[("layer.newSolid", json!({})), ("effect.apply", json!({"effect": "Tint"})), ("edit.clear", json!({}))],
        &[("edit.duplicate", json!({"layers": ["A", "B"]})), ("layer.sequence", json!({}))],
        // The second light is below the first, which the composition itself would use.
        &[
            ("layer.environment", json!({"layer": "A", "on": true})),
            ("layer.newLight", json!({"name": "Top", "kind": "Environment"})),
            ("layer.select", json!({"layers": ["A"]})),
            ("layer.newLight", json!({"name": "Below", "kind": "Environment"})),
            ("light.environmentBackground", json!({})),
        ],
        // The tracker made last, not the layer's first.
        &[("track.new", json!({"layer": "A"})), ("track.new", json!({"layer": "A"})), ("track.options", json!({"name": "Hand"})), ("track.delete", json!({}))],
        &[("layer.select", json!({"layers": ["A"]})), ("layer.select", json!({"layers": ["B"], "add": true})), ("edit.label", json!({"label": "Blue"}))],
        &[("time.set", json!({"time": 1})), ("prop.addKey", json!({"layer": "A", "path": "transform/scale"})), ("edit.splitLayer", json!({"layers": ["B"]}))],
    ];
    for steps in steps {
        let last = steps.last().unwrap().0;
        let (mut active, mut named) = (fixture(), fixture());
        let untouched = named.s.project.comp(named.other).unwrap().layers.clone();
        active.s.open_comp(active.main);
        for (command, params) in *steps {
            let mut in_main = params.clone();
            in_main["comp"] = json!(named.main.0);
            assert_eq!(run(&mut named.s, command, in_main), run(&mut active.s, command, params.clone()), "{command} before {last}");
        }
        let layers = |f: &Fixture, comp: ItemId| f.s.project.comp(comp).unwrap().layers.clone();
        assert_eq!(layers(&named, named.main), layers(&active, active.main), "{last}");
        assert_eq!(layers(&named, named.other), untouched, "{last}: the active composition");
    }
}

#[test]
fn a_new_layer_in_a_composition_without_a_selection_goes_on_top_and_is_selected_there() {
    let Fixture { mut s, main, .. } = fixture();
    s.activate_comp_none();
    s.state.comp_selections.clear();
    let new = LayerId(run(&mut s, "layer.newNull", json!({"comp": "Main"}))["layer"].as_u64().unwrap());
    assert_eq!(stack(&s, main)[0].0, new);
    assert_eq!(live(&s), CompSelection::default(), "nothing is selected while no composition is active");
    s.open_comp(main);
    assert_eq!(live(&s), CompSelection { layers: vec![new], ..Default::default() });
}

/// A command can remove from a composition that is not active what is selected there.
#[test]
fn opening_a_composition_does_not_select_what_was_removed_from_it() {
    let Fixture { mut s, main, a, other } = fixture();
    let blur = run(&mut s, "effect.apply", json!({"comp": "Main", "layers": ["A"], "effect": "Gaussian Blur"}))["effects"][0].clone();
    run(&mut s, "effect.remove", json!({"comp": "Main", "layer": "A", "effect": blur}));
    s.open_comp(main);
    assert_eq!((live(&s).layers, live(&s).props), (vec![a], vec![]));

    s.open_comp(other);
    let made = run(&mut s, "layer.newNull", json!({"comp": "Main"}))["layer"].clone();
    run(&mut s, "edit.clear", json!({"comp": "Main", "layers": [made]}));
    s.open_comp(main);
    assert_eq!(live(&s).layers, []);
}

#[test]
fn opening_a_composition_selects_what_was_selected_in_it_meanwhile() {
    let Fixture { mut s, main, other, .. } = fixture();
    let selected = live(&s);
    let b = run(&mut s, "layer.select", json!({"comp": "Main", "layers": ["B"]}))[0].as_u64().map(LayerId).unwrap();
    assert_eq!(live(&s), selected);
    s.open_comp(main);
    assert_eq!(live(&s), CompSelection { layers: vec![b], ..Default::default() });
    s.open_comp(other);
    assert_eq!(live(&s), selected);
}

/// Clear acts in the composition it names, and a person goes on where they were in the active one.
#[test]
fn clearing_in_a_named_composition_leaves_the_active_one_as_it_was() {
    let Fixture { mut s, main, other, .. } = fixture();
    let tracker = run(&mut s, "track.new", json!({"layer": "X"}))["tracker"].as_u64().unwrap();
    let text = run(&mut s, "layer.newText", json!({"text": "typing"}))["layer"].as_u64().unwrap();
    run(&mut s, "text.edit", json!({"layer": text}));
    let layers = |s: &Session, comp: ItemId| s.project.comp(comp).unwrap().layers.clone();
    let state = |s: &Session| (s.state.active_comp, live(s), s.state.text_edit.clone(), s.state.current_track, layers(s, other));
    let (before, main_before) = (state(&s), layers(&s, main));
    assert!(before.2.is_some() && before.3.is_some_and(|(_, t)| t == tracker), "a text layer is being edited, and a track is current");

    let made = LayerId(run(&mut s, "layer.newNull", json!({"comp": "Main"}))["layer"].as_u64().unwrap());
    let with_null = layers(&s, main);
    run(&mut s, "edit.clear", json!({"comp": "Main"}));
    assert_eq!((layers(&s, main), state(&s)), (main_before, before.clone()));
    assert!(s.undo());
    assert_eq!((layers(&s, main), state(&s)), (with_null, before.clone()), "one step");

    // While a command runs in the other composition, that one is the active one in every way.
    let there = run(&mut s, "engine.batch", json!({"comp": "Main", "steps": [{"command": "editor.state"}]}))["results"][0].clone();
    assert_eq!((&there["active_comp"], &there["current_track"], &there["text_edit"]), (&json!(main.0), &Value::Null, &Value::Null), "{there}");
    assert_eq!(state(&s), before);

    // A refused command, and one that panics, go back to the active composition too.
    let opacity = s.project.comp(main).unwrap().layer(made).unwrap().props.prop("transform/opacity").unwrap().uid;
    s.state.comp_selections.insert(main, CompSelection { layers: vec![made], props: vec![(made, opacity)], ..Default::default() });
    assert!(s.execute_checked("edit.cut", json!({"comp": "Main"})).is_err());
    assert_eq!(state(&s), before);
    assert!(s.execute_checked("test.panic", json!({"comp": "Main"})).is_err());
    assert_eq!(state(&s), before);
}

/// What was selected in a composition before a command left nothing selected there is not taken.
#[test]
fn a_command_that_names_only_the_composition_takes_nothing_when_nothing_is_selected_there() {
    let steps: &[&[(&str, Value)]] = &[
        &[("layer.select", json!({"layers": []}))],
        &[("layer.select", json!({"layers": ["B"]})), ("edit.clear", json!({}))],
        // The playhead is at the start of the layer: there is nothing to split.
        &[("edit.splitLayer", json!({"layers": ["B"]}))],
    ];
    for steps in steps {
        let Fixture { mut s, main, .. } = fixture();
        // Split Layer leaves selected keys selected.
        s.state.comp_selections.get_mut(&main).unwrap().keys.clear();
        let named = |params: &Value| {
            let mut params = params.clone();
            params["comp"] = json!(main.0);
            params
        };
        for (command, params) in *steps {
            run(&mut s, command, named(params));
        }
        let before = stack(&s, main);
        assert_eq!(run(&mut s, "edit.clear", named(&json!({}))), json!(0), "after {steps:?}");
        assert_eq!(stack(&s, main), before, "after {steps:?}");
    }
}

/// The commands read and write no file.
struct NoFiles;

impl crate::Services for NoFiles {
    fn read_file(&self, _: &str) -> std::io::Result<Vec<u8>> {
        Err(std::io::ErrorKind::Unsupported.into())
    }
    fn write_file(&self, _: &str, _: &[u8]) -> std::io::Result<()> {
        Err(std::io::ErrorKind::Unsupported.into())
    }
}

/// Command families that work with files, the application and its windows and jobs.
const OUTSIDE_COMPOSITIONS: &[&str] = &[
    "app",
    "cache",
    "file",
    "footage",
    "help",
    "jobs",
    "library",
    "mediaBrowser",
    "prefs",
    "render",
    "renderQueue",
    "script",
    "scriptui",
    "shortcuts",
    "storage",
    "templates",
    "window",
];

/// What a command that takes any of these parameters is given besides `comp`. No layer is among
/// them: the command finds its layers, keys and points in the selection.
fn samples() -> Vec<(&'static str, Value)> {
    vec![
        ("add", json!(true)),
        ("amount", json!(10)),
        ("anchor", json!([3, 3])),
        ("animator", json!(1)),
        ("blendMode", json!("Multiply")),
        ("channel", json!("red")),
        ("color", json!("#ff0000")),
        ("control", json!(0)),
        ("delta", json!(0.5)),
        ("dir", json!("up")),
        ("direction", json!("forward")),
        ("duration", json!(1)),
        ("dx", json!(3)),
        ("dy", json!(4)),
        ("effect", json!("Gaussian Blur")),
        ("end", json!(1.5)),
        ("expression", json!("wiggle(1,2)")),
        ("factor", json!(2)),
        ("frames", json!(2)),
        ("index", json!(1)),
        ("interpolation", json!("hold")),
        ("item", json!("Other")),
        ("kind", json!("rect")),
        ("label", json!("Blue")),
        ("mask", json!(1)),
        ("matte", json!("Shape")),
        ("mode", json!("add")),
        ("name", json!("Zed")),
        ("on", json!(true)),
        ("parent", json!("B")),
        ("path", json!("transform/opacity")),
        ("percent", json!(50)),
        ("pin", json!(1)),
        ("point", json!([20, 20])),
        ("points", json!([[3, 3, 0], [9, 9, 0.1]])),
        ("position", json!([5, 5])),
        ("property", json!("transform/opacity")),
        ("range", json!([0, 2])),
        ("rotation", json!(20)),
        ("scale", json!(0.5)),
        ("seconds", json!(0.5)),
        ("segment", json!(0)),
        ("start", json!(0.5)),
        ("steps", json!([{"command": "layer.newNull"}, {"command": "layer.rename", "params": {"name": "Zed"}}])),
        ("style", json!("dropShadow")),
        ("switch", json!("motionBlur")),
        ("t", json!(0.5)),
        ("target", json!("B")),
        ("text", json!("t")),
        ("time", json!(0.7)),
        ("to", json!("top")),
        ("tool", json!("star")),
        ("value", json!(40)),
        ("vertex", json!(1)),
        ("vertices", json!(TRIANGLE)),
        ("view", json!("Front")),
        ("width", json!(80)),
        ("x", json!(3)),
        ("y", json!(4)),
    ]
}

/// A session at the same place as `s`, without its history.
fn copy(s: &Session) -> Session {
    Session { project: s.project.clone(), state: s.state.clone(), services: s.services.clone(), ..Default::default() }
}

/// Opening another composition ends the current tracker of the one it leaves, a command that runs in
/// another one does not. To compare the two, `left` gets its tracker back.
fn keep_tracker(s: &mut Session, left: ItemId, tracker: Option<(LayerId, Uid)>) {
    if s.state.active_comp != Some(left) && tracker.is_some() {
        s.state.comp_selections.entry(left).or_default().current_track = tracker;
        // The command can have removed it.
        s.sanitize_state();
    }
}

/// Run `command` and make `other` active again when it opened nothing. Returns the state of the
/// editor after it with its reply, what it asks of the interface and the number of undo steps.
fn outcome(s: &mut Session, command: &str, params: &Value, other: ItemId) -> Value {
    let (from, mut tracker) = (s.active_comp_id().unwrap(), s.state.current_track);
    s.drain_events();
    let mut reply = s.execute(command, params.clone()).map_err(|e| e.to_string());
    let mut events = s.drain_events();
    // How long a job took is in both.
    if let Ok(Value::Object(reply)) = &mut reply {
        reply.remove("progress");
    }
    events.retain(|e| params.get("wait").is_none() || !matches!(e, crate::Event::Toast { .. }));
    s.cancel_job("all");
    // Not every command lets go of what it removed when it was selected.
    s.sanitize_state();
    if s.state.active_comp == Some(from) {
        tracker = s.state.current_track;
        s.open_comp(other);
    }
    keep_tracker(s, from, tracker);
    let mut state = json!(s.state);
    // The order in which this test opened the compositions.
    state["recent_comps"].take();
    state["reply"] = json!(reply);
    state["events"] = json!(events);
    state["undo"] = json!(s.history.undo.len());
    state
}

#[test]
fn every_command_does_in_a_composition_it_names_what_it_does_in_the_active_one() {
    // One of them purges the caches that every session shares.
    super::roto::hold_roto_cache_test_lock();
    let samples = samples();
    let mut acted = 0;
    for all_kinds in [false, true] {
        let Fixture { mut s, main, a, other } = fixture();
        s.services = std::sync::Arc::new(NoFiles);
        s.open_comp(main);
        run(&mut s, "mask.new", json!({"layer": a.0, "vertices": TRIANGLE, "closed": true}));
        run(&mut s, "layer.newText", json!({"text": "hello"}));
        run(&mut s, "track.new", json!({"layer": a.0}));
        run(&mut s, "time.set", json!({"time": 1}));
        s.state.project_selection = vec![main];
        s.state.selected_layers = vec![a];
        if !all_kinds {
            s.state.selected_props.clear();
            s.state.selected_keys.clear();
        }
        let active = copy(&s);
        s.open_comp(other);
        keep_tracker(&mut s, main, active.state.current_track);
        for spec in crate::command_specs() {
            let family = spec.id.split('.').next().unwrap();
            let apart =
                crate::session::IN_ACTIVE_COMP.contains(&spec.id) || ["comp.open", "text.edit", "text.setSelection", "text.moveCaret"].contains(&spec.id);
            // Models and plug-ins are files too.
            if apart || OUTSIDE_COMPOSITIONS.contains(&family) || spec.id.contains(".model.") || spec.id.starts_with("effect.plugins.") {
                continue;
            }
            let mut params = json!({"comp": main.0});
            let accepted = crate::commands::accepted_params(spec.params).unwrap();
            let given: Vec<_> = samples.iter().filter(|(k, _)| accepted.iter().any(|a| a == k)).collect();
            for with in [vec![], given] {
                let bare = with.is_empty();
                for (k, v) in with {
                    params[*k] = v.clone();
                }
                // In the background it would depend on the machine how far a job came by now.
                if accepted.iter().any(|a| a == "wait") {
                    params["wait"] = json!(true);
                }
                let (mut there, mut named) = (copy(&active), copy(&s));
                let expected = outcome(&mut there, spec.id, &params, other);
                let got = outcome(&mut named, spec.id, &params, other);
                for (what, value) in expected.as_object().unwrap() {
                    assert_eq!(&got[what], value, "{} {params}: {what}, against that composition being active", spec.id);
                }
                assert!(named.project == there.project, "{} {params}: the project", spec.id);
                assert!(named.state.visits.is_empty(), "{}", spec.id);
                acted += usize::from(there.project != active.project);
                if bare && accepted.is_empty() {
                    break;
                }
            }
        }
    }
    assert!(acted > 150, "only {acted} calls changed the project");
}

/// A command that opens a composition leaves it open, and Shift+Esc goes back to the one that was
/// active before, not to the one `comp` named.
#[test]
fn a_composition_opened_by_a_command_that_names_another_stays_open() {
    let recent = |s: &Session| (s.state.active_comp.unwrap(), s.state.recent_comps.clone());
    let Fixture { mut s, main, other, .. } = fixture();
    let (selected, in_main) = (live(&s), s.state.comp_selections[&main].clone());
    run(&mut s, "comp.open", json!({"comp": "Main"}));
    assert_eq!((recent(&s), live(&s)), ((main, vec![other]), in_main));
    run(&mut s, "comp.open", json!({"comp": "Other"}));
    assert_eq!((recent(&s), live(&s)), ((other, vec![main]), selected));

    let made = run(&mut s, "layer.precompose", json!({"comp": "Main", "layers": ["B"], "name": "Made", "open": true}));
    let made = ItemId(made["comp"].as_u64().unwrap());
    assert_eq!(recent(&s), (made, vec![other, main]));
    // The composition before the open one in its hierarchy, whichever is active.
    run(&mut s, "comp.open", json!({"comp": "Other"}));
    run(&mut s, "comp.activateRecent", json!({"comp": "Main"}));
    assert_eq!(recent(&s), (made, vec![other, main]));

    // Closing a composition that is not active changes nothing else.
    run(&mut s, "comp.close", json!({"comp": "Main"}));
    assert_eq!((recent(&s), s.state.open_comps.contains(&main)), ((made, vec![other, main]), false));
    run(&mut s, "comp.close", json!({}));
    assert_eq!(recent(&s).0, other);

    // Also in a batch, where the steps after it act in the composition it opened.
    run(
        &mut s,
        "engine.batch",
        json!({"comp": "Main", "steps": [{"command": "comp.open", "params": {"comp": "Made"}}, {"command": "layer.newNull", "params": {"name": "N"}}]}),
    );
    assert_eq!(s.active_comp_id(), Some(made));
    assert_eq!(s.active_comp().unwrap().layers[0].name, "N");
    // Closing the one a person sees goes on to the next, not back to it.
    run(&mut s, "engine.batch", json!({"comp": "Main", "steps": [{"command": "comp.close", "params": {"comp": "Made"}}]}));
    assert_eq!((s.active_comp_id(), &s.state.open_comps), (Some(other), &vec![other]));
    // The one a person sees can also go away.
    let new = new_comp(&mut s, "New");
    run(&mut s, "edit.undo", json!({"comp": "Main"}));
    assert!(s.project.comp(new).is_none());
    assert_eq!(s.state.active_comp, Some(other));
}

/// The steps of a batch act in the composition it names, and one that fails takes all back.
#[test]
fn a_batch_acts_in_the_composition_it_names() {
    let Fixture { mut s, main, other, .. } = fixture();
    let (before, selected, steps) = (s.project.clone(), live(&s), s.history.undo.len());
    let new = json!({"command": "layer.newNull"});
    let batch = |last: Value| json!({"comp": "Main", "steps": [new, {"command": "layer.rename", "params": {"name": "Zed"}}, last]});
    for refused in [
        json!({"command": "layer.rename", "params": {"layer": "nothing", "name": "Zed"}}),
        json!({"command": "layer.precompose", "params": {"layers": ["B"], "open": true, "mode": "nothing"}}),
    ] {
        assert!(s.execute_checked("engine.batch", batch(refused)).is_err());
        assert_eq!((&s.project, s.active_comp_id(), live(&s)), (&before, Some(other), selected.clone()));
    }
    run(&mut s, "engine.batch", batch(json!({"command": "layer.newSolid", "params": {"comp": "Other", "name": "Y"}})));
    let has = |s: &Session, comp: ItemId, name: &str| s.project.comp(comp).unwrap().layers.iter().any(|l| l.name == name);
    assert_eq!((has(&s, main, "Zed"), has(&s, other, "Zed")), (true, false));
    assert_eq!((has(&s, main, "Y"), has(&s, other, "Y")), (false, true));
    assert_eq!((s.active_comp_id(), s.history.undo.len()), (Some(other), steps + 1));
    assert_eq!(live(&s).layers, [s.project.comp(other).unwrap().layers[0].id]);
}

#[test]
fn only_the_active_composition_has_a_text_editor() {
    let Fixture { mut s, main, .. } = fixture();
    run(&mut s, "layer.newText", json!({"comp": "Main", "text": "there", "name": "T"}));
    run(&mut s, "layer.newText", json!({"text": "here", "name": "T"}));
    run(&mut s, "edit.copy", json!({"comp": "Main", "layers": ["B"]}));
    run(&mut s, "text.edit", json!({"layer": "T"}));
    let editor = s.state.text_edit.clone();
    for (command, params) in [("text.edit", json!({})), ("text.setSelection", json!({"start": 0})), ("text.moveCaret", json!({"to": "end"}))] {
        let mut params = params;
        params["comp"] = json!("Main");
        let refused = s.execute_checked(command, params).unwrap_err().to_string();
        assert!(refused.contains("open it first"), "{command}: {refused}");
    }
    // Commands that change the text or the layers of the other composition do that.
    run(&mut s, "text.insert", json!({"comp": "Main", "layer": "T", "text": "!", "range": [5, 5]}));
    let text = |s: &Session, comp: ItemId| {
        let layer = s.project.comp(comp).unwrap().layers.iter().find(|l| l.name == "T").unwrap();
        serde_json::to_value(&layer.props.prop("text/sourceText").unwrap().value).unwrap().to_string()
    };
    assert!(text(&s, main).contains("there!"), "{}", text(&s, main));
    let layers = s.project.comp(main).unwrap().layers.len();
    run(&mut s, "edit.paste", json!({"comp": "Main"}));
    assert_eq!(s.project.comp(main).unwrap().layers.len(), layers + 1);
    assert_eq!(s.state.text_edit, editor);
    assert!(text(&s, s.active_comp_id().unwrap()).contains("here"));
    run(&mut s, "text.endEdit", json!({"comp": "Main"}));
    assert_eq!(s.state.text_edit, editor);
    // The editor notices when a command that runs elsewhere changes its text or removes its layer.
    let elsewhere = |command: &str, params: Value| json!({"comp": "Main", "steps": [{"command": command, "params": params}]});
    run(&mut s, "engine.batch", elsewhere("layer.setText", json!({"comp": "Other", "layer": "T", "text": "new"})));
    assert_ne!(s.state.text_edit.as_ref().unwrap().session, editor.unwrap().session);
    run(&mut s, "engine.batch", elsewhere("edit.clear", json!({"comp": "Other", "layers": ["T"]})));
    assert_eq!(s.state.text_edit, None);
}

/// A step of a batch that runs elsewhere can come back to the composition a person sees. It finds the
/// text editor there, and leaves it as it would without the batch.
#[test]
fn a_step_back_in_the_active_composition_works_in_its_text_editor() {
    let Fixture { mut s, main, other, .. } = fixture();
    run(&mut s, "layer.newText", json!({"text": "hello", "name": "T"}));
    run(&mut s, "text.edit", json!({"layer": "T"}));
    run(&mut s, "text.setSelection", json!({"start": 1, "end": 4}));
    let steps = [
        ("text.insert", json!({"comp": "Other", "text": "!"})),
        ("text.setSelection", json!({"comp": "Other", "start": 0, "end": 2})),
        ("text.moveCaret", json!({"comp": "Other", "to": "end"})),
        ("text.edit", json!({"comp": "Other", "layer": "T", "caret": 1})),
    ];
    let mut direct = copy(&s);
    for (command, params) in &steps {
        run(&mut direct, command, params.clone());
        let step = json!({"command": command, "params": params});
        run(
            &mut s,
            "engine.batch",
            json!({"comp": "Main", "steps": [{"command": "layer.newNull"}, step, {"command": "layer.rename", "params": {"name": "Zed"}}]}),
        );
        let state = |s: &Session| {
            (s.project.comp(other).unwrap().layers.clone(), live(s), s.active_comp_id(), s.state.text_edit.as_ref().map(|e| (e.layer, e.range())))
        };
        assert_eq!(state(&s), state(&direct), "{command}");
        // The next step is in the composition of the batch again.
        let [made] = s.selected_layers_in(main) else { panic!("{command}") };
        assert_eq!(s.project.comp(main).unwrap().layer(*made).unwrap().name, "Zed", "{command}");
    }
}

/// However a command comes back to the composition a person sees, its text editor is there: also when
/// the composition the command ran in is gone, or when a script goes to and fro.
#[test]
fn the_text_editor_is_there_whenever_its_composition_is_active() {
    let delete = |made: ItemId| json!({"command": "project.delete", "params": {"items": [made.0]}});
    let insert = json!({"command": "text.insert", "params": {"comp": "Other", "text": "!"}});
    type Case<'a> = (&'a str, &'a dyn Fn(&mut Session, ItemId), std::ops::Range<usize>);
    let cases: [Case; 4] = [
        ("deleted", &|s, made| drop(run(s, "engine.batch", json!({"comp": "Made", "steps": [delete(made)]}))), 1..4),
        ("deleted, then typed", &|s, made| drop(run(s, "engine.batch", json!({"comp": "Made", "steps": [delete(made), insert]}))), 2..2),
        ("undone", &|s, _| drop(run(s, "edit.undo", json!({"comp": "Made"}))), 1..4),
        (
            "a script",
            &|s, made| {
                let other = s.active_comp_id().unwrap();
                s.in_comp(made, |s| {
                    s.activate_comp(other);
                    run(s, "text.insert", json!({"text": "!"}));
                    s.activate_comp(made);
                });
            },
            2..2,
        ),
    ];
    for (name, command, range) in cases {
        let Fixture { mut s, main, other, .. } = fixture();
        run(&mut s, "layer.newText", json!({"text": "hello", "name": "T"}));
        // The next composition in the tabs becomes active when the active one is gone.
        run(&mut s, "comp.close", json!({"comp": main.0}));
        let made = new_comp(&mut s, "Made");
        s.open_comp(other);
        run(&mut s, "text.edit", json!({"layer": "T"}));
        run(&mut s, "text.setSelection", json!({"start": 1, "end": 4}));
        command(&mut s, made);
        assert_eq!((s.active_comp_id(), s.state.text_edit.as_ref().map(|e| e.range())), (Some(other), Some(range)), "{name}");
    }
}

/// A command that names a composition finds the tracker made last there, and the active composition
/// keeps its own. Opening another composition ends the current track, as ever.
#[test]
fn a_named_composition_has_its_own_current_tracker() {
    let Fixture { mut s, main, a, other } = fixture();
    let made = new_comp(&mut s, "Made");
    s.open_comp(other);
    // Of two trackers, the second one: the layer's first is current anyway.
    let mut second = |comp: &str, layer: &str| {
        run(&mut s, "track.new", json!({"comp": comp, "layer": layer}));
        run(&mut s, "track.new", json!({"comp": comp, "layer": layer}))["tracker"].as_u64().unwrap()
    };
    let (there, here) = (second("Main", "A"), second("Other", "X"));
    assert_eq!(s.state.comp_selections[&main].current_track, Some((a, there)));
    // Also when the composition it ran in is gone, and this one becomes active for it.
    run(&mut s, "comp.close", json!({"comp": main.0}));
    run(&mut s, "engine.batch", json!({"comp": "Made", "steps": [{"command": "project.delete", "params": {"items": [made.0]}}]}));
    assert_eq!((s.active_comp_id(), s.state.current_track.map(|(_, t)| t)), (Some(other), Some(here)));
    s.open_comp(main);
    s.open_comp(other);
    assert_eq!(s.state.current_track, None);
}

/// A panic goes on through [`Session::in_comp`] after a person is back where they were.
#[test]
fn a_panic_in_another_composition_goes_back_to_the_active_one() {
    let Fixture { mut s, main, other, .. } = fixture();
    let selected = live(&s);
    let r: crate::Result<()> = crate::guard::guarded("a job's result", || s.in_comp(main, |_| panic!("a panic")));
    assert!(r.is_err());
    assert_eq!((s.active_comp_id(), live(&s)), (Some(other), selected));
}

/// The commands a command runs in the compositions it makes select nothing in the active one.
#[test]
fn a_command_that_fills_other_compositions_leaves_the_selection() {
    let Fixture { mut s, main, .. } = fixture();
    s.open_comp(main);
    let selected = live(&s);
    let made = run(&mut s, "comp.vr.extractCubemap", json!({}));
    assert_eq!(live(&s).layers, [LayerId(made["layer"].as_u64().unwrap())]);
    s.open_comp(main);
    assert_eq!(live(&s), selected);
}

#[test]
fn a_composition_that_does_not_exist_is_refused() {
    let Fixture { mut s, .. } = fixture();
    let (project, time) = (s.project.clone(), s.time());
    // Whether or not the command itself takes `comp`.
    for (command, params) in [("layer.newNull", json!({})), ("time.set", json!({"time": 3})), ("keys.easyEase", json!({})), ("edit.copy", json!({}))] {
        for comp in [json!("Nothing"), json!(999_999)] {
            let mut params = params.clone();
            params["comp"] = comp;
            let refused = s.execute_checked(command, params);
            assert!(matches!(refused, Err(crate::EngineError::NoSuchComp(_))), "{command}: {refused:?}");
        }
    }
    let refused = s.execute_checked("comp.open", json!({"comp": "Nothing"}));
    assert!(matches!(refused, Err(crate::EngineError::NoComp)), "{refused:?}");
    assert_eq!((&s.project, s.time()), (&project, time));
}

/// The files arrive after the command ended, and the region of interest is drawn on the composition a
/// person sees.
#[test]
fn a_command_that_names_a_composition_leaves_what_a_person_sees() {
    use effectcraft_project::{Footage, FootageKind};
    struct Stills;
    impl crate::Importer for Stills {
        fn probe(&self, path: &str) -> Result<Footage, String> {
            Ok(Footage { path: path.into(), kind: FootageKind::Still, width: 64, height: 32, has_video: true, ..Default::default() })
        }
    }
    let Fixture { mut s, main, other, .. } = fixture();
    s.importer = Some(std::sync::Arc::new(Stills));
    let selected = live(&s);
    run(&mut s, "file.import", json!({"comp": "Main", "paths": ["/drop/a.png"], "addToComp": true, "background": true}));
    s.wait_jobs();
    let added = s.project.comp(main).unwrap().layers.iter().find(|l| l.name == "a.png").unwrap().id;
    assert_eq!(s.state.comp_selections[&main].layers, [added]);
    assert_eq!((s.active_comp_id(), live(&s)), (Some(other), selected));

    // The composition is gone when the files arrive, and a new one has its number.
    let gone = new_comp(&mut s, "Gone");
    s.open_comp(other);
    run(&mut s, "file.import", json!({"comp": "Gone", "paths": ["/drop/b.png"], "addToComp": true, "background": true}));
    assert!(s.undo());
    assert_eq!(new_comp(&mut s, "New"), gone);
    s.open_comp(other);
    s.wait_jobs();
    assert!(s.project.items.values().any(|i| i.name == "b.png"));
    assert_eq!((stack(&s, gone), s.active_comp_id()), (vec![], Some(other)));
    let result = &s.job_log.last().unwrap().result;
    assert!(result["errors"].to_string().contains("composition"), "{result}");
    // A new composition from the files needs no other one.
    run(&mut s, "file.import", json!({"comp": "New", "paths": ["/drop/c.png"], "newComp": true, "addToComp": true, "background": true}));
    run(&mut s, "project.delete", json!({"items": [gone.0]}));
    s.wait_jobs();
    assert_eq!(s.job_log.last().unwrap().result["errors"], json!([]));
    s.open_comp(other);

    run(&mut s, "view.setRegionOfInterest", json!({"rect": [10, 20, 30, 30]}));
    let region = s.state.region_of_interest;
    run(&mut s, "comp.scale", json!({"comp": "Main", "factor": 2}));
    assert_eq!(s.state.region_of_interest, region);
}

/// These tell about the active composition, or treat one that is not active in a way of their own.
#[test]
fn commands_that_stay_in_the_active_composition() {
    for id in crate::session::IN_ACTIVE_COMP {
        assert!(crate::commands::find(id).is_some(), "{id}");
    }
    let Fixture { mut s, main, other, .. } = fixture();
    let state = run(&mut s, "editor.state", json!({"comp": "Main"}));
    assert_eq!((&state["active_comp"], &state["selected_layers"]), (&json!(other.0), &json!(s.state.selected_layers)));
    let summary = run(&mut s, "project.summary", json!({"comp": "Main"}));
    assert_eq!((&summary["activeComp"], &summary["selectedLayers"]), (&json!(other.0), &json!(s.state.selected_layers)));
    // The still of a composition that is not active is its poster frame.
    run(&mut s, "time.set", json!({"comp": "Main", "time": 2}));
    run(&mut s, "comp.setPosterTime", json!({"comp": "Main"}));
    run(&mut s, "time.set", json!({"comp": "Main", "time": 1}));
    let s = &mut s;
    run(s, "file.createProxy", json!({"comp": "Main", "kind": "still"}));
    let span = &s.project.render_queue.last().unwrap().settings.time_span;
    assert!(matches!(span, effectcraft_project::render_queue::TimeSpan::Custom { start, .. } if start.seconds() == 2.0), "{span:?}");
    // The file opens on the composition a person sees, also when a command in another one saves it.
    s.visit_comp(main);
    assert_eq!(s.saved_view().active_comp, Some(other));
}
