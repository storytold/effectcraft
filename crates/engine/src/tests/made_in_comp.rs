//! What a command makes is selected in the composition it was made in, whichever one is active.

use effectcraft_project::{ItemId, LayerId, Uid};
use serde_json::{Value, json};

use super::{rig3d, timeline};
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
    ItemId(run(s, "comp.new", json!({"name": name, "width": 64, "height": 64, "frameRate": 30, "duration": 4}))["comp"].as_u64().unwrap())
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
    fixture_in(Session::default())
}

fn fixture_in(mut s: Session) -> Fixture {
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

#[test]
fn several_layers_made_in_one_call_are_placed_as_in_the_active_composition() {
    let (_dir, path) = super::tmp("rigged.gltf");
    std::fs::write(&path, rig3d::RIGGED).unwrap();
    let with_model = || {
        let mut f = fixture_in(rig3d::session());
        run(&mut f.s, "layer.newModel", json!({"comp": "Main", "path": path, "name": "Model"}));
        f
    };
    acts_as_in_the_active_comp(with_model, "light.fromModel", json!({}));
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
        &[("effect.apply", json!({"layers": ["A"], "effect": "Gaussian Blur"})), ("effect.toggle", json!({"layer": "A"}))],
        // The instance made last, not the layer's first.
        &[
            ("effect.apply", json!({"layers": ["A"], "effect": "Roto Brush & Refine Edge"})),
            ("effect.apply", json!({"layers": ["A"], "effect": "Roto Brush & Refine Edge"})),
            ("roto.clearStrokes", json!({})),
        ],
        // The one on the selected layer A, not the composition's first, on B.
        &[
            ("effect.apply", json!({"layers": ["B", "A"], "effect": "Roto Brush & Refine Edge"})),
            ("effect.apply", json!({"layers": ["Shape"], "effect": "Tint"})),
            ("roto.clearStrokes", json!({})),
        ],
        // What is selected in the active composition (a key, a mask and a point of it) stays there.
        &[("layer.newText", json!({})), ("edit.clear", json!({}))],
        &[("layer.newText", json!({})), ("edit.cut", json!({})), ("edit.paste", json!({}))],
        &[("layer.newText", json!({})), ("edit.duplicate", json!({}))],
        &[("layer.newText", json!({})), ("edit.label", json!({"label": "Blue"}))],
        &[("layer.newText", json!({})), ("edit.copy", json!({})), ("edit.paste", json!({}))],
        &[("layer.newText", json!({})), ("edit.copyWithPropertyLinks", json!({})), ("edit.paste", json!({}))],
        &[("layer.newText", json!({})), ("edit.copyWithRelativePropertyLinks", json!({})), ("edit.paste", json!({}))],
        // The effect made last goes, not the layer it is on.
        &[("layer.newSolid", json!({})), ("effect.apply", json!({"effect": "Tint"})), ("edit.clear", json!({}))],
        &[("effect.apply", json!({"layers": ["A"], "effect": "Tint"})), ("track.property", json!({}))],
        &[("edit.duplicate", json!({"layers": ["A", "B"]})), ("layer.sequence", json!({}))],
        &[("layer.newText", json!({"text": ""})), ("text.edit", json!({}))],
        &[("anim.reveal", json!({"kind": "keyframes"}))],
        &[("markers.set", json!({"new": true, "time": 1})), ("layer.newNull", json!({})), ("markers.convert", json!({"index": 0}))],
        &[("layer.newCamera", json!({})), ("camera.setFocusToLayer", json!({"layer": "A"}))],
        &[("layer.newCamera", json!({})), ("layer.newLight", json!({})), ("light.controlWithCamera", json!({}))],
        // The second camera and light are below the first, which the comp itself would use.
        &[
            ("layer.newCamera", json!({"name": "Top"})),
            ("layer.select", json!({"layers": ["A"]})),
            ("layer.newCamera", json!({"name": "Below"})),
            ("camera.orbitNull", json!({})),
        ],
        &[
            ("layer.environment", json!({"layer": "A", "on": true})),
            ("layer.newLight", json!({"name": "Top", "kind": "Environment"})),
            ("layer.select", json!({"layers": ["A"]})),
            ("layer.newLight", json!({"name": "Below", "kind": "Environment"})),
            ("light.environmentBackground", json!({})),
        ],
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
    let b = run(&mut s, "layer.select", json!({"comp": "Main", "layers": ["B"]}))[0].as_u64().map(LayerId).unwrap();
    s.open_comp(main);
    assert_eq!(live(&s), CompSelection { layers: vec![b], ..Default::default() });
    s.open_comp(other);
    assert_eq!(live(&s), CompSelection::default());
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

    // A refused command, and one that panics, go back to the active composition too.
    let opacity = s.project.comp(main).unwrap().layer(made).unwrap().props.prop("transform/opacity").unwrap().uid;
    s.state.comp_selections.insert(main, CompSelection { layers: vec![made], props: vec![(made, opacity)], ..Default::default() });
    assert!(s.execute_checked("edit.cut", json!({"comp": "Main"})).is_err());
    assert_eq!(state(&s), before);
    assert!(s.in_comp(main, |_| -> crate::Result<()> { panic!("a fault in a command") }).is_err());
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
