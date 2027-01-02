//! Warp Stabilizer and 3D Camera Tracker analyses, and Roto Brush and Object Matte mattes, follow
//! their input: the layer's frames, its masks, the effects above them and a precomp's contents
//! (#3535, #3565). Edits that leave the input as it was (effects below, names, labels) keep them.

use effectcraft_effects::camera_tracker::{TRACKS, TRACKS_KEY};
use effectcraft_effects::roto::{FROZEN, INPUT_KEY};
use effectcraft_effects::warp_stab::{ANALYSIS, ANALYSIS_KEY};
use effectcraft_keyframe::Value;
use effectcraft_project::{ItemId, LayerId, Project};
use serde_json::{Value as Json, json};

use super::{COMP, open};
use crate::Session;

const CLIP: LayerId = LayerId(3);
const WARP: u64 = 26;
const TRACKER: u64 = 54;
const ROTO: u64 = 86;

/// `analysed-0.24.ecproj`: the clip of `tracked-0.22.ecproj` with a mask and, in order, a Warp Stabilizer, a 3D Camera
/// Tracker, a Gaussian Blur and a Roto Brush.
const ANALYSED: &str = include_str!("fixtures/analysed-0.24.ecproj");

/// Which keys an analysis saves.
#[derive(Clone, Copy, Debug)]
enum Saved {
    /// Today's: the input to the instance.
    Input,
    /// Before #3535: the layer's frames only (still recognised).
    Frames,
}

/// The key an analysis of instance `uid` (no Detailed Analysis) saves.
fn key(p: &Project, uid: u64, saved: Saved) -> String {
    let layer = p.comp(COMP).unwrap().layer(CLIP).unwrap();
    match saved {
        Saved::Input => crate::analysis::frames_key::analysis_key(p, COMP, layer, uid),
        Saved::Frames => crate::analysis::frames_key::signature(p, COMP, layer),
    }
}

/// Give the Warp Stabilizer and the tracker an analysis of the clip as it is now, saved with
/// `saved` keys, and reopen the project.
fn analyse(s: &mut Session, saved: Saved) {
    let mut p = (*s.project).clone();
    let set = |p: &mut Project, uid: u64, data: &str, id: &str, key: &str| {
        let g = p.comp_mut(COMP).unwrap().layer_mut(CLIP).unwrap().props.find_group_mut(uid).unwrap();
        g.prop_mut(data).unwrap().value = Value::Str(format!("saved {data}"));
        g.prop_mut(id).unwrap().value = Value::Str(key.into());
    };
    // The Warp Stabilizer is above the tracker: its analysis is part of the tracker's input.
    let k = key(&p, WARP, saved);
    set(&mut p, WARP, ANALYSIS, ANALYSIS_KEY, &k);
    let k = key(&p, TRACKER, saved);
    set(&mut p, TRACKER, TRACKS, TRACKS_KEY, &k);
    *s = open(&p.to_json());
    run(s, "renderQueue.add", json!({"comp": COMP.0, "format": "png", "output": "frame.png"}));
    assert_eq!(analysed(s), [true, true], "{saved:?}");
}

/// Whether the Warp Stabilizer and the tracker still have their analysis.
fn analysed(s: &Session) -> [bool; 2] {
    let layer = s.project.comp(COMP).unwrap().layer(CLIP).unwrap();
    let has = |uid: u64, id: &str| matches!(&layer.props.find_group(uid).unwrap().prop(id).unwrap().value, Value::Str(s) if !s.is_empty());
    [has(WARP, ANALYSIS), has(TRACKER, TRACKS)]
}

fn run(s: &mut Session, cmd: &str, params: Json) -> Json {
    s.execute_checked(cmd, params).unwrap()
}

fn undo(s: &mut Session) {
    run(s, "edit.undo", json!({}));
}

/// An edit, its effect on the two analyses, and that undo brings them back.
fn check(s: &mut Session, cmd: &str, params: Json, kept: [bool; 2]) {
    assert_eq!(analysed(s), [true, true], "before {cmd} {params}");
    run(s, cmd, params.clone());
    assert_eq!(analysed(s), kept, "{cmd} {params}");
    undo(s);
    assert_eq!(analysed(s), [true, true], "undo of {cmd} {params}");
}

#[test]
fn masks_and_effects_above_are_part_of_the_input() {
    for saved in [Saved::Input, Saved::Frames] {
        masks_and_effects_above(saved);
    }
}

fn masks_and_effects_above(saved: Saved) {
    let mut s = open(ANALYSED);
    analyse(&mut s, saved);
    // The layer's mask is under every effect.
    check(&mut s, "prop.set", json!({"layer": CLIP.0, "path": "masks/#1/expansion", "value": 3}), [false, false]);
    // The Warp Stabilizer is above the tracker: its settings change the tracker's input only.
    check(&mut s, "prop.set", json!({"layer": CLIP.0, "path": "effects/#1/stabilization/smoothness", "value": 20}), [true, false]);
    // The Gaussian Blur and the Roto Brush are below both.
    check(&mut s, "prop.set", json!({"layer": CLIP.0, "path": "effects/#3/blurriness", "value": 4}), [true, true]);
    run(&mut s, "layer.rename", json!({"layer": CLIP.0, "name": "Renamed"}));
    assert_eq!(analysed(&s), [true, true]);
    // The Effects switch turns the Warp Stabilizer (above the tracker) off.
    check(&mut s, "layer.setSwitch", json!({"layers": [CLIP.0], "switch": "effects", "value": false}), [true, false]);
    // While it is off, the effects above draw nothing: editing them keeps the analyses.
    run(&mut s, "layer.setSwitch", json!({"layers": [CLIP.0], "switch": "effects", "value": false}));
    analyse(&mut s, saved);
    check(&mut s, "prop.set", json!({"layer": CLIP.0, "path": "effects/#1/stabilization/smoothness", "value": 20}), [true, true]);
    run(&mut s, "layer.setSwitch", json!({"layers": [CLIP.0], "switch": "effects", "value": true}));
    assert_eq!(analysed(&s), [true, false]);
    analyse(&mut s, saved);

    // An effect moved above the Warp Stabilizer is part of both inputs, and its settings too.
    s.edit("blur first", None, |p, _| {
        let fx = p.comp_mut(COMP).unwrap().layer_mut(CLIP).unwrap().props.sub_mut("effects").unwrap();
        let blur = fx.children.remove(2);
        fx.children.insert(0, blur);
        Ok(())
    })
    .unwrap();
    assert_eq!(analysed(&s), [false, false]);
    analyse(&mut s, saved);
    check(&mut s, "prop.set", json!({"layer": CLIP.0, "path": "effects/#1/blurriness", "value": 4}), [false, false]);

    // Saved and reopened, they still match, and a mask edit still clears them.
    let mut s = open(&s.project.to_json());
    run(&mut s, "renderQueue.add", json!({"comp": COMP.0, "format": "png", "output": "frame.png"}));
    assert_eq!(analysed(&s), [true, true]);
    check(&mut s, "prop.set", json!({"layer": CLIP.0, "path": "masks/#1/expansion", "value": 3}), [false, false]);
}
#[test]
fn a_precomps_contents_are_part_of_the_input() {
    for saved in [Saved::Input, Saved::Frames] {
        precomp_contents(saved);
    }
}

fn precomp_contents(saved: Saved) {
    let mut s = open(ANALYSED);
    // Pre-compose the clip, leaving its masks and effects on the precomp layer.
    let r = run(&mut s, "layer.precompose", json!({"layers": [CLIP.0], "mode": "leave"}));
    let inner = ItemId(r["comp"].as_u64().unwrap());
    let inner_layer = |s: &Session, comp: ItemId| s.project.comp(comp).unwrap().layers[0].id.0;
    let clip = inner_layer(&s, inner);
    analyse(&mut s, saved);
    // Edits inside the precomp change the frames.
    check(&mut s, "prop.set", json!({"comp": inner.0, "layer": clip, "path": "transform/opacity", "value": 50}), [false, false]);
    check(&mut s, "effect.apply", json!({"comp": inner.0, "layers": [clip], "effect": "ec.blur.gaussian"}), [false, false]);
    check(&mut s, "layer.timing", json!({"comp": inner.0, "layers": [clip], "out": 0.25}), [false, false]);
    // A label or comment inside it doesn't. A name does: expressions find layers by name.
    s.edit("label", None, |p, _| {
        let l = p.comp_mut(inner).unwrap().layer_mut(LayerId(clip)).unwrap();
        l.label = effectcraft_color::Label::Pink;
        l.comment = "a note".into();
        Ok(())
    })
    .unwrap();
    assert_eq!(analysed(&s), [true, true]);
    check(&mut s, "layer.rename", json!({"comp": inner.0, "layer": clip, "name": "Inner"}), [false, false]);

    // A precomp inside the precomp: its contents too.
    let r = run(&mut s, "layer.precompose", json!({"comp": inner.0, "layers": [clip], "mode": "leave"}));
    let deeper = ItemId(r["comp"].as_u64().unwrap());
    assert_eq!(analysed(&s), [false, false], "pre-composing inside the precomp changes its contents");
    analyse(&mut s, saved);
    let clip = inner_layer(&s, deeper);
    check(&mut s, "prop.set", json!({"comp": deeper.0, "layer": clip, "path": "transform/opacity", "value": 50}), [false, false]);

    // Saved and reopened, they still match, and an edit inside still clears them.
    let mut s = open(&s.project.to_json());
    run(&mut s, "renderQueue.add", json!({"comp": COMP.0, "format": "png", "output": "frame.png"}));
    assert_eq!(analysed(&s), [true, true]);
    check(&mut s, "prop.set", json!({"comp": deeper.0, "layer": clip, "path": "transform/opacity", "value": 50}), [false, false]);
}

/// The Enable Motion Blur switch of the comp a precomp layer is in decides for the layers inside
/// it, at any depth: toggling it changes the input where one of them can be blurred, and only there.
#[test]
fn the_containing_comps_motion_blur_switch_is_part_of_a_blurred_precomps_input() {
    let mut s = open(ANALYSED);
    let r = run(&mut s, "layer.precompose", json!({"layers": [CLIP.0], "mode": "leave"}));
    let inner = r["comp"].as_u64().unwrap();
    let clip = s.project.comp(ItemId(inner)).unwrap().layers[0].id.0;
    let toggle = |s: &mut Session, kept: [bool; 2]| {
        analyse(s, Saved::Input);
        check(s, "comp.setSwitch", json!({"comp": COMP.0, "switch": "motionBlur"}), kept);
    };
    toggle(&mut s, [true, true]);
    run(&mut s, "layer.setSwitch", json!({"comp": inner, "layers": [clip], "switch": "motionBlur", "value": true}));
    toggle(&mut s, [false, false]);
    // One precomp deeper, the layer between them not blurred itself.
    let r = run(&mut s, "layer.precompose", json!({"comp": inner, "layers": [clip], "mode": "move"}));
    let deeper = r["comp"].as_u64().unwrap();
    toggle(&mut s, [false, false]);
    // A mask set to On blurs without its layer's switch.
    run(&mut s, "layer.setSwitch", json!({"comp": deeper, "layers": [clip], "switch": "motionBlur", "value": false}));
    toggle(&mut s, [true, true]);
    let r = run(&mut s, "mask.new", json!({"comp": deeper, "layer": clip, "vertices": [[0, 0], [50, 0], [50, 40]], "closed": true}));
    run(&mut s, "layer.mask.motionBlur", json!({"comp": deeper, "layer": clip, "mask": r["mask"], "mode": "on"}));
    toggle(&mut s, [false, false]);
}

/// The Input Key and the frozen matte of instance `uid`, a Roto Brush or an Object Matte.
fn matte(s: &Session, comp: ItemId, layer: LayerId, uid: u64) -> [String; 2] {
    let g = s.project.comp(comp).unwrap().layer(layer).unwrap().props.find_group(uid).unwrap();
    [INPUT_KEY, FROZEN].map(|id| crate::roto::str_of(g, id))
}

/// Freeze it, as far as the project goes: `key` and a stand-in for the matte.
fn freeze(s: &mut Session, comp: ItemId, layer: LayerId, uid: u64, key: &str) {
    let g = std::sync::Arc::make_mut(&mut s.project).comp_mut(comp).unwrap().layer_mut(layer).unwrap().props.find_group_mut(uid).unwrap();
    g.get_mut(INPUT_KEY).unwrap().value = Value::Str(key.into());
    g.get_mut(FROZEN).unwrap().value = Value::Str("saved matte".into());
}

fn input_key(s: &Session, layer: LayerId, uid: u64) -> String {
    crate::roto::input_key(&s.project, COMP, s.project.comp(COMP).unwrap().layer(layer).unwrap(), uid)
}

/// An edit that no layer's input is made from.
fn edit_elsewhere(s: &mut Session) {
    run(s, "renderQueue.add", json!({"comp": COMP.0, "format": "png", "output": "frame.png"}));
}

#[test]
fn a_frozen_matte_on_a_precomp_follows_what_is_in_it() {
    let mut s = open(ANALYSED);
    let r = run(&mut s, "layer.precompose", json!({"layers": [CLIP.0], "mode": "leave"}));
    let inner = ItemId(r["comp"].as_u64().unwrap());
    let clip = s.project.comp(inner).unwrap().layers[0].id;
    let r = run(&mut s, "layer.precompose", json!({"comp": inner.0, "layers": [clip.0], "mode": "leave"}));
    let deeper = ItemId(r["comp"].as_u64().unwrap());
    let deep_clip = s.project.comp(deeper).unwrap().layers[0].id;
    // Before #3565 a key didn't cover the contents. Such a key is kept as it is: the matte hashes it.
    let today = input_key(&s, CLIP, ROTO);
    let earlier = crate::analysis::frames_key::input_key(&s.project, COMP, s.project.comp(COMP).unwrap().layer(CLIP).unwrap(), ROTO);
    assert_ne!(today, earlier);
    for key in [today, earlier] {
        freeze(&mut s, COMP, CLIP, ROTO, &key);
        s = open(&s.project.to_json());
        edit_elsewhere(&mut s);
        let frozen = [key, "saved matte".to_string()];
        assert_eq!(matte(&s, COMP, CLIP, ROTO), frozen, "reopened");
        for (comp, layer) in [(inner, clip), (deeper, deep_clip)] {
            run(&mut s, "prop.set", json!({"comp": comp.0, "layer": layer.0, "path": "transform/opacity", "value": 50}));
            assert_eq!(matte(&s, COMP, CLIP, ROTO), [input_key(&s, CLIP, ROTO), String::new()]);
            undo(&mut s);
            assert_eq!(matte(&s, COMP, CLIP, ROTO), frozen);
        }
        // What only shows the comp or a layer in it changes no frame.
        s.edit("label", None, |p, _| {
            let c = p.comp_mut(inner).unwrap();
            c.work_area.1 = c.work_area.0;
            let l = c.layer_mut(clip).unwrap();
            l.label = effectcraft_color::Label::Pink;
            l.comment = "a note".into();
            Ok(())
        })
        .unwrap();
        assert_eq!(matte(&s, COMP, CLIP, ROTO), frozen, "labels");
    }
}

/// The key and the matte of an instance are part of the input of those below it, and of the layers
/// that show its comp. An edit that drops them all leaves keys that hold from then on.
#[test]
fn the_keys_of_mattes_made_from_each_other_hold_after_an_edit_drops_them_all() {
    let mut s = open(ANALYSED);
    let r = run(&mut s, "layer.precompose", json!({"layers": [CLIP.0], "mode": "move"}));
    let inner = ItemId(r["comp"].as_u64().unwrap());
    let clip = s.project.comp(inner).unwrap().layers[0].id;
    let shown = s.project.comp(COMP).unwrap().layers[0].id;
    let object_matte = |s: &mut Session, comp: ItemId, layer: LayerId| {
        run(s, "effect.apply", json!({"comp": comp.0, "layers": [layer.0], "effect": effectcraft_effects::object_matte::ID}));
        s.project.comp(comp).unwrap().layer(layer).unwrap().effects().unwrap().groups().last().unwrap().uid
    };
    let below = object_matte(&mut s, inner, clip);
    let outside = object_matte(&mut s, COMP, shown);
    let all = [(inner, clip, ROTO), (inner, clip, below), (COMP, shown, outside)];
    let mattes = |s: &Session| all.map(|(comp, layer, uid)| matte(s, comp, layer, uid));
    // One after the other: freezing one changes the input of the next.
    for (comp, layer, uid) in all {
        edit_elsewhere(&mut s);
        let key = matte(&s, comp, layer, uid)[0].clone();
        freeze(&mut s, comp, layer, uid, &key);
    }
    edit_elsewhere(&mut s);
    let frozen = mattes(&s);
    assert!(frozen.iter().all(|m| m[1] == "saved matte"), "{frozen:?}");

    // The blur is above all of them.
    s.roto_pending.clear();
    run(&mut s, "prop.set", json!({"comp": inner.0, "layer": clip.0, "path": "effects/#3/blurriness", "value": 4}));
    let dropped = mattes(&s);
    assert!(dropped.iter().zip(&frozen).all(|(now, was)| now[0] != was[0] && now[1].is_empty()), "{dropped:?}");
    // The Roto Brush has no strokes to propagate.
    assert_eq!(s.roto_pending, [all[1], all[2]]);
    edit_elsewhere(&mut s);
    assert_eq!(mattes(&s), dropped);
}

/// Every edit checks the analyses, and writing out what a large precomp draws takes milliseconds.
#[test]
fn an_edit_outside_a_precomp_does_not_write_its_contents_out_again() {
    for saved in [Saved::Input, Saved::Frames] {
        let mut s = open(ANALYSED);
        let r = run(&mut s, "layer.precompose", json!({"layers": [CLIP.0], "mode": "leave"}));
        let inner = ItemId(r["comp"].as_u64().unwrap());
        let clip = s.project.comp(inner).unwrap().layers[0].id;
        analyse(&mut s, saved);
        let written = s.precomp_keys.written;
        assert!(written > 0);
        // The precomp layer itself, below its analyses, and another item.
        check(&mut s, "prop.set", json!({"layer": CLIP.0, "path": "transform/opacity", "value": 50}), [true, true]);
        run(&mut s, "project.rename", json!({"item": COMP.0, "name": "Renamed"}));
        assert_eq!(analysed(&s), [true, true]);
        assert_eq!(s.precomp_keys.written, written, "{saved:?}");

        run(&mut s, "prop.set", json!({"comp": inner.0, "layer": clip.0, "path": "transform/opacity", "value": 50}));
        assert_eq!(analysed(&s), [false, false]);
        assert!(s.precomp_keys.written > written, "{saved:?}");
    }
}

/// Precomps used many times, nested deeply or (in a broken project) in a cycle are keyed in
/// bounded time, and an edit deep inside still changes the key.
#[test]
fn shared_deep_and_cyclic_precomps_are_keyed_in_bounded_time() {
    use effectcraft_color::Label;
    use effectcraft_project::{ItemKind, LayerSource};
    let mut s = open(ANALYSED);
    let r = run(&mut s, "layer.precompose", json!({"layers": [CLIP.0], "mode": "leave"}));
    let inner = ItemId(r["comp"].as_u64().unwrap());
    let mut p = (*s.project).clone();
    let template = p.comp(inner).unwrap().clone();
    // 40 comps, each drawing the next one twice (2^40 paths if each were walked), the last
    // drawing the first.
    let ids: Vec<ItemId> = (0..40).map(|i| p.add_item(&format!("Nest {i}"), Label::default(), None, ItemKind::Comp(template.clone().into()))).collect();
    for (i, id) in ids.iter().enumerate() {
        let next = ids[(i + 1) % ids.len()];
        let mut layer = template.layers[0].clone();
        layer.source = LayerSource::Comp { item: next };
        let c = p.comp_mut(*id).unwrap();
        c.layers.push(layer.clone());
        layer.id = LayerId(layer.id.0 + 1000);
        c.layers.push(layer);
    }
    p.comp_mut(inner).unwrap().layers[0].source = LayerSource::Comp { item: ids[0] };
    let key = |p: &Project| crate::analysis::frames_key::analysis_key(p, COMP, p.comp(COMP).unwrap().layer(CLIP).unwrap(), WARP);
    let start = std::time::Instant::now();
    let before = key(&p);
    assert!(start.elapsed() < std::time::Duration::from_secs(2), "{:?}", start.elapsed());
    p.comp_mut(ids[10]).unwrap().background = [1.0, 0.0, 0.0];
    assert_ne!(key(&p), before);
}
