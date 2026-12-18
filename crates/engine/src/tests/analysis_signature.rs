//! Warp Stabilizer, 3D Camera Tracker and Roto Brush keys saved by 0.24 keep matching their
//! layer's frames after edits that don't change them, and a real change still clears them.

use effectcraft_effects::camera_tracker::{TRACKS, TRACKS_KEY};
use effectcraft_effects::roto::{FROZEN, INPUT_KEY};
use effectcraft_effects::warp_stab::{ANALYSIS, ANALYSIS_KEY};
use effectcraft_keyframe::Value;
use effectcraft_project::{ColorSpace, Footage, GroupKind, ItemId, ItemKind, LayerId, Node, ParamUi, Project, PropGroup};
use serde_json::json;

use super::{COMP, open};
use crate::Session;

const CLIP: LayerId = LayerId(3);
const WARP: u64 = 26;
const TRACKER: u64 = 54;
const ROTO: u64 = 86;

/// Saved by 0.24.1 (before #3534/#3536): the clip of `tracked-0.22.ecproj` with Time Remap, a
/// mask, a Gaussian Blur and a Roto Brush, its analyses replaced by short stand-ins. The keys
/// are the ones that version computed for it.
const ANALYSED_0_24: &str = include_str!("fixtures/analysed-0.24.ecproj");
const SIGNATURE_0_24: &str = "03efb7c4b0f27b65";
const ROTO_INPUT_0_24: &str = "7b319ce93027617c";

/// The (data, key) of the Warp Stabilizer, the 3D Camera Tracker and the Roto Brush.
fn saved(s: &Session) -> [(String, String); 3] {
    let layer = s.project.comp(COMP).unwrap().layer(CLIP).unwrap();
    let get = |uid: u64, data: &str, key: &str| {
        let params = crate::camera_track::static_params(layer.props.find_group(uid).unwrap());
        let text = |id: &str| match params.get(id) {
            Some(Value::Str(s)) => s.clone(),
            other => panic!("{id}: {other:?}"),
        };
        (text(data), text(key))
    };
    [get(WARP, ANALYSIS, ANALYSIS_KEY), get(TRACKER, TRACKS, TRACKS_KEY), get(ROTO, FROZEN, INPUT_KEY)]
}

fn add_to_render_queue(s: &mut Session) {
    s.execute_checked("renderQueue.add", json!({"comp": COMP.0, "format": "png", "output": "frame.png"})).unwrap();
}

#[test]
fn saved_analysis_keys_distinguish_mpeg_picture_clocks() {
    use crate::analysis::frames_key;
    use effectcraft_project::ItemKind;

    let mut project = Project::from_json(ANALYSED_0_24).unwrap();
    let set_clock = |p: &mut Project, enabled| {
        let ItemKind::Footage(f) = &mut p.item_mut(ItemId(1)).unwrap().kind else { panic!("expected footage") };
        f.path = "clip.mpg".into();
        f.codec = "MPEG-2".into();
        f.mpeg_picture_clock = enabled;
    };
    set_clock(&mut project, false);
    let keys = |p: &Project| {
        let layer = p.comp(COMP).unwrap().layer(CLIP).unwrap();
        (frames_key::analysis_key(p, COMP, layer, WARP), frames_key::legacy::signatures(p, COMP, layer))
    };
    let old = open(&project.to_json());
    let (indexed, legacy) = keys(&old.project);
    assert!(!legacy.is_empty());
    let reopened = open(&old.project.to_json());
    assert_eq!(keys(&reopened.project).0, indexed);

    set_clock(&mut project, true);
    let reopened = open(&project.to_json());
    let (reconstructed, legacy) = keys(&reopened.project);
    assert_ne!(reconstructed, indexed);
    assert!(legacy.is_empty());
}

#[test]
fn automatic_reload_preserves_the_mpeg_picture_clock_until_an_undoable_reload() {
    use effectcraft_project::{Footage, ItemKind};
    use std::sync::Arc;

    struct Probe(Footage);
    impl crate::Importer for Probe {
        fn probe(&self, _: &str) -> Result<Footage, String> {
            Ok(self.0.clone())
        }

        fn probe_with_origin(&self, path: &str, requested: bool) -> Result<Footage, String> {
            assert!(requested, "the saved edit still requests picture timing");
            self.probe(path)
        }
    }

    let mut s = open(ANALYSED_0_24);
    let id = ItemId(1);
    let p = Arc::make_mut(&mut s.project);
    let ItemKind::Footage(f) = &mut p.item_mut(id).unwrap().kind else { panic!("expected footage") };
    f.path = "clip.ts".into();
    f.codec = "MPEG-2".into();
    f.mpeg_picture_clock = true;
    let indexed = Footage { mpeg_picture_clock: false, ..f.clone() };
    let picture = f.clone();
    let layer = p.comp(COMP).unwrap().layer(CLIP).unwrap();
    let key = crate::analysis::frames_key::analysis_key(p, COMP, layer, WARP);
    let layer = p.comp_mut(COMP).unwrap().layer_mut(CLIP).unwrap();
    layer.props.find_group_mut(WARP).unwrap().get_mut(ANALYSIS_KEY).unwrap().value = Value::Str(key);
    assert!(!saved(&s)[0].0.is_empty());
    s.mark_saved();
    let before = saved(&s);
    let reloads = s.footage_reloads.load(std::sync::atomic::Ordering::Relaxed);
    s.footage_stamps.insert(picture.path.clone(), (1, 1));
    // A partially written file may still probe successfully with identical
    // duration and rate. Neither the fallback nor its metadata should stick.
    s.importer = Some(Arc::new(Probe(indexed.clone())));
    let scan = |s: &mut Session, stamp| crate::footage_reload::apply_stamps(s, vec![(picture.path.clone(), Some(stamp))]).unwrap();
    assert_eq!(scan(&mut s, (2, 1))["reloaded"], 0);
    assert!(matches!(&s.project.item(id).unwrap().kind, ItemKind::Footage(f) if *f == picture));
    assert_eq!(saved(&s), before);
    assert!(s.footage_reloads.load(std::sync::atomic::Ordering::Relaxed) > reloads);
    assert!(!s.warp_pending.contains(&(COMP, CLIP, WARP)));
    // A deferred scan changes no item, so it keeps the saved snapshot: an edit and its Undo
    // read as saved again.
    assert!(!s.is_dirty());
    s.execute_checked("project.rename", json!({"item": COMP.0, "name": "Renamed"})).unwrap();
    assert!(s.is_dirty());
    s.execute_checked("edit.undo", json!({})).unwrap();
    assert!(!s.is_dirty(), "a deferred reload must not detach the saved baseline");

    // Restoring the original bytes and stamp should resume the original edit.
    s.importer = Some(Arc::new(Probe(picture.clone())));
    assert_eq!(scan(&mut s, (1, 1))["reloaded"], 1);
    assert_eq!(saved(&s), before);
    assert!(!s.is_dirty());
    assert!(s.history.undo.is_empty());

    s.importer = Some(Arc::new(Probe(indexed.clone())));
    crate::footage_reload::reload_items(&mut s, &[id]).unwrap();
    assert!(matches!(&s.project.item(id).unwrap().kind, ItemKind::Footage(f) if *f == indexed));
    assert!(saved(&s)[0].0.is_empty());
    assert!(s.warp_pending.contains(&(COMP, CLIP, WARP)));
    s.execute_checked("edit.undo", json!({})).unwrap();
    assert!(matches!(&s.project.item(id).unwrap().kind, ItemKind::Footage(f) if *f == picture));
    assert_eq!(saved(&s), before);
}

#[test]
fn analyses_saved_by_0_24_survive_edits_that_keep_their_frames() {
    let mut s = open(ANALYSED_0_24);
    let before = saved(&s);
    assert_eq!(before[0], ("saved analysis".into(), SIGNATURE_0_24.into()));
    assert_eq!(before[1], ("saved tracks".into(), SIGNATURE_0_24.into()));
    assert_eq!(before[2], ("saved frozen".into(), ROTO_INPUT_0_24.into()));

    add_to_render_queue(&mut s);
    assert_eq!(saved(&s), before);
    s.execute_checked("edit.undo", json!({})).unwrap();
    assert_eq!(saved(&s), before);

    // Saved and reopened, the keys still match.
    let mut s = open(&s.project.to_json());
    add_to_render_queue(&mut s);
    assert_eq!(saved(&s), before);

    // Other frames: all three are cleared (the Roto Brush gets a new key), and undo brings them back.
    s.execute_checked("layer.timing", json!({"layer": CLIP.0, "out": 0.25})).unwrap();
    let after = saved(&s);
    assert_eq!(after[0], (String::new(), String::new()));
    assert_eq!(after[1], (String::new(), String::new()));
    assert_eq!(after[2].0, "");
    assert_ne!(after[2].1, ROTO_INPUT_0_24);
    s.execute_checked("edit.undo", json!({})).unwrap();
    assert_eq!(saved(&s), before);

    // Time Remap is part of the frames.
    s.execute_checked("prop.set", json!({"layer": CLIP.0, "path": "timeRemap", "value": 0.3})).unwrap();
    assert!(saved(&s).iter().all(|(data, _)| data.is_empty()));
    s.execute_checked("edit.undo", json!({})).unwrap();

    // The Roto Brush's input also has the layer's masks and the effects above it.
    s.execute_checked("prop.set", json!({"layer": CLIP.0, "path": "effects/#3/blurriness", "value": 4})).unwrap();
    let after = saved(&s);
    assert_eq!(after[2].0, "");
    assert_ne!(after[2].1, ROTO_INPUT_0_24);
    s.execute_checked("edit.undo", json!({})).unwrap();
    s.execute_checked("prop.set", json!({"layer": CLIP.0, "path": "masks/#1/expansion", "value": 3})).unwrap();
    assert_eq!(saved(&s)[2].0, "");
    s.execute_checked("edit.undo", json!({})).unwrap();
    assert_eq!(saved(&s), before);
}

/// 0.24 hashed each effect's UI hints into the Roto Brush's key, and opening a project takes the
/// current ones: the legacy text puts back Gaussian Blur's 0.24 Blurriness range (#3460).
#[test]
fn legacy_roto_keys_hash_the_0_24_blurriness_range() {
    let s = open(ANALYSED_0_24);
    let layer = s.project.comp(COMP).unwrap().layer(CLIP).unwrap();
    let is_blur = |kind: &GroupKind| matches!(kind, GroupKind::Effect { effect } if effect == "ec.blur.gaussian");
    let blur = layer.effects().and_then(|fx| fx.groups().find(|g| is_blur(&g.kind))).expect("the fixture has a Gaussian Blur above the Roto Brush");
    let mut as_0_24 = blur.clone();
    as_0_24.get_mut("blurriness").unwrap().ui = ParamUi::Slider { min: 0.0, max: 3000.0, slider_min: 0.0, slider_max: 50.0, decimals: 1 };
    assert_eq!(crate::analysis::frames_key::legacy::effect_text(blur, [0.0; 2]), format!("{as_0_24:?}"));
}

/// Add Grain, Match Grain and Remove Grain as EffectCraft wrote them before #4368 gave them
/// After Effects' missing controls (their shape is unchanged since 0.24.1).
const GRAIN_0_24: &str = include_str!("fixtures/grain-0.24.json");

/// [`ANALYSED_0_24`] with the three grain effects of [`GRAIN_0_24`] above its Roto Brush, and
/// the Roto Brush Input Key 0.24 computed for that stack: its hash of the frames' signature, the
/// masks and the `Debug` text of each effect above, as the grain effects were before they
/// gained their controls.
fn grain_above_the_brush_0_24() -> String {
    use crate::analysis::frames_key::legacy;
    let mut v: serde_json::Value = serde_json::from_str(ANALYSED_0_24).unwrap();
    let grain: Vec<serde_json::Value> = serde_json::from_str(GRAIN_0_24).unwrap();
    let max_uid = |g: &serde_json::Value| {
        g.to_string().split("\"uid\":").skip(1).filter_map(|s| s.split(|c: char| !c.is_ascii_digit()).next()?.parse::<u64>().ok()).max()
    };
    let next = grain.iter().filter_map(max_uid).max().unwrap() + 1;
    let layer = &mut v["items"]["2"]["kind"]["layers"][0];
    let effects = layer["props"]["children"].as_array_mut().unwrap().iter_mut().find(|c| c["match"] == "effects").unwrap();
    let list = effects["children"].as_array_mut().unwrap();
    let at = list.iter().position(|g| g["uid"] == ROTO).unwrap();
    for (i, g) in grain.into_iter().enumerate() {
        list.insert(at + i, g);
    }
    v["next_id"] = next.into();
    // The grain effects as saved, not yet brought up to date (that happens when it is opened).
    let saved = Project::from_json(&v.to_string()).unwrap();
    let saved_layer = saved.comp(COMP).unwrap().layer(CLIP).unwrap();
    let is_grain = |g: &&PropGroup| matches!(&g.kind, GroupKind::Effect { effect } if effect.starts_with("ec.noise.") && effect.ends_with("grain"));
    let grain: Vec<PropGroup> = saved_layer.effects().unwrap().groups().filter(is_grain).cloned().collect();
    assert_eq!(grain.len(), 3);
    // The rest of the stack as 0.24 hashed it: the opened fixture, whose key the legacy text
    // reproduces (see `analyses_saved_by_0_24_survive_edits_that_keep_their_frames`), with the
    // signature that gives that key. The fixture's 3D Camera Tracker holds a stand-in Solve that
    // 0.24 didn't have when it made the key; the first edit clears it (the solve is checked
    // with the tracks), so the key is reproduced from the project as an edit leaves it.
    let mut s = open(ANALYSED_0_24);
    add_to_render_queue(&mut s);
    let c = s.project.comp(COMP).unwrap();
    let layer = c.layer(CLIP).unwrap();
    let size = crate::roto::layer_size(&s.project, c, layer);
    let sigs = legacy::signatures(&s.project, COMP, layer);
    let sig = sigs.into_iter().find(|sig| legacy::input_key_of(sig.clone(), layer, ROTO, size) == ROTO_INPUT_0_24).expect("0.24's key is reproduced");
    // 0.24 hashed the grain effects' plain `Debug`: the legacy text of an instance as it was
    // then has nothing to put back.
    for g in &grain {
        assert_eq!(legacy::effect_text(g, size), format!("{g:?}"), "{}", g.name);
    }
    let mut stack = layer.clone();
    let effects = stack.props.sub_mut("effects").unwrap();
    let at = effects.children.iter().position(|n| matches!(n, Node::Group(g) if g.uid == ROTO)).unwrap();
    for (i, g) in grain.into_iter().enumerate() {
        effects.children.insert(at + i, Node::Group(g));
    }
    let key = legacy::input_key_of(sig, &stack, ROTO, size);
    assert_ne!(key, ROTO_INPUT_0_24);
    let fx = &mut v["items"]["2"]["kind"]["layers"][0]["props"]["children"];
    let roto = fx.as_array_mut().unwrap().iter_mut().find(|c| c["match"] == "effects").unwrap()["children"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|g| g["uid"] == ROTO)
        .unwrap();
    let input = roto["children"].as_array_mut().unwrap().iter_mut().find(|c| c["match"] == INPUT_KEY).unwrap();
    input["value"]["v"] = key.into();
    v.to_string()
}

/// #4368 gave the grain effects new controls. Opening an old project adds them (at values that
/// render as before) and refreshes Sampling Process's options, so the instance's `Debug` text
/// changes: the Roto Brush's analysis below them is kept all the same, through save and reopen,
/// and a changed control above it still clears it.
#[test]
fn legacy_roto_keys_survive_the_grain_controls_added_above_them() {
    let old = grain_above_the_brush_0_24();
    let mut s = open(&old);
    let before = saved(&s);
    assert_eq!(before[2].0, "saved frozen");
    // Opening it changed the grain effects' text: the plain 0.24 hash wouldn't match any more.
    let unopened = Project::from_json(&old).unwrap();
    let grain = |p: &Project| -> Vec<String> {
        let fx = p.comp(COMP).unwrap().layer(CLIP).unwrap().effects().unwrap();
        fx.groups().filter(|g| matches!(&g.kind, GroupKind::Effect { effect } if effect.contains("grain"))).map(|g| format!("{g:?}")).collect()
    };
    assert_eq!(grain(&unopened).len(), 3);
    assert!(grain(&unopened).iter().zip(grain(&s.project)).all(|(a, b)| *a != b));

    add_to_render_queue(&mut s);
    assert_eq!(saved(&s), before);
    let mut s = open(&s.project.to_json());
    add_to_render_queue(&mut s);
    assert_eq!(saved(&s), before, "saved and reopened");

    // A changed control above the brush, old or new, clears its analysis; undo brings it back.
    for (path, value) in [
        ("effects/#4/tweaking/intensity", json!(2.0)),
        ("effects/#4/application/channelBalance/redShadows", json!(2.0)),
        ("effects/#5/sampling/sourceFrame", json!(0)),
        ("effects/#5/blendWithOriginal/amount", json!(50)),
        ("effects/#6/fineTuning/chromaSuppression", json!(1.0)),
        ("effects/#6/sampling/samplingProcess", json!(1)),
    ] {
        s.execute_checked("prop.set", json!({"layer": CLIP.0, "path": path, "value": value})).unwrap();
        let after = saved(&s);
        assert_eq!(after[2].0, "", "{path}");
        assert_ne!(after[2].1, before[2].1, "{path}");
        s.execute_checked("edit.undo", json!({})).unwrap();
        assert_eq!(saved(&s), before, "{path} undone");
    }
}

/// The text keys are made from today, written field by field (#3536). It changes only when this
/// test is changed with it: a new field of a type it writes doesn't compile until it is decided
/// in `analysis::frames_key`, and renaming a field or variant doesn't change it.
#[test]
fn signature_text_is_pinned() {
    let s = open(ANALYSED_0_24);
    let layer = s.project.comp(COMP).unwrap().layer(CLIP).unwrap();
    let key = r#"frames/1;footage=1;footage;path="/tmp/effectcraft-3456-shake.mp4";kind=video;w=160;h=120;par=1.0;rate=12/1;nativeRate=none;duration=254016000000;video=true;audio=false;alpha=ignore;matte=[0.0, 0.0, 0.0];loop=1;codec="H.264 (High)";frames=0;profile{rec709;};layer=none;fields=off;invertAlpha=false;linearLight=false;preserveRgb=false;cineon;log=false;points=[0.0, 1023.0, 95.0, 685.0, 1.7, 20.0];units=10bit;data=none;page=0;alphabetical=false;startTimecode=none;fileTimecode=none;placedPage=false;in=0;out=254016000000;start=0;stretch=100.0;timeRemap{prop="timeRemap";name="Time Remap";scalar=0.0;spatial=false;key=0;scalar=0.2;interp=linear/linear;continuous=false;autoBezier=false;spatialIn=[0.0, 0.0, 0.0];spatialOut=[0.0, 0.0, 0.0];spatialAuto=true;spatialContinuous=false;roving=false;muted=false;key=254016000000;scalar=1.0;interp=linear/linear;continuous=false;autoBezier=false;spatialIn=[0.0, 0.0, 0.0];spatialOut=[0.0, 0.0, 0.0];spatialAuto=true;spatialContinuous=false;roving=false;muted=false;expr=none;};compRate{rate=12/1;};"#;
    assert_eq!(crate::analysis::frames_key::signature_text(&s.project, COMP, layer), key);
}

/// Analysing the clip again, as far as the keys go: today's keys, with stand-ins for the
/// analyses, written one effect at a time from the top as the analyses run (each one's key covers
/// the effects above it). Returns the layer's frames signature and the Roto Brush's Input Key.
fn analyse_again(s: &mut Session) -> (String, String) {
    let layer = s.project.comp(COMP).unwrap().layer(CLIP).unwrap();
    let signature = crate::analysis::frames_key::signature(&s.project, COMP, layer);
    let write = |s: &mut Session, uid: u64, values: [(&str, &str); 2]| {
        s.edit("analyse", None, |p, _| {
            let g = p.comp_mut(COMP).unwrap().layer_mut(CLIP).unwrap().props.find_group_mut(uid).unwrap();
            for (id, value) in values {
                g.get_mut(id).unwrap().value = Value::Str(value.into());
            }
            Ok(())
        })
        .unwrap();
    };
    write(s, WARP, [(ANALYSIS, "saved analysis"), (ANALYSIS_KEY, &signature)]);
    write(s, TRACKER, [(TRACKS, "saved tracks"), (TRACKS_KEY, &signature)]);
    // The Roto Brush's key covers the effects above it: the analyses above changed it.
    let layer = s.project.comp(COMP).unwrap().layer(CLIP).unwrap();
    let input = crate::roto::input_key(&s.project, COMP, layer, ROTO);
    write(s, ROTO, [(INPUT_KEY, &input), (FROZEN, "saved frozen")]);
    (signature, input)
}

/// Keys made today (after analysing again) match through edits, undo and save/reopen too, and
/// renaming or relabelling never drops them.
#[test]
fn todays_keys_survive_edits_that_keep_their_frames() {
    let mut s = open(ANALYSED_0_24);
    let (signature, input) = analyse_again(&mut s);
    assert_ne!(signature, SIGNATURE_0_24);
    let before = saved(&s);
    assert_eq!(before[0].1, signature);
    assert_eq!(before[2], ("saved frozen".into(), input));

    add_to_render_queue(&mut s);
    assert_eq!(saved(&s), before);
    s.execute_checked("edit.undo", json!({})).unwrap();
    assert_eq!(saved(&s), before);
    let mut s = open(&s.project.to_json());
    add_to_render_queue(&mut s);
    assert_eq!(saved(&s), before);
    // Offline and back online (#3534).
    for missing in [true, false] {
        if let Some(effectcraft_project::ItemKind::Footage(f)) = std::sync::Arc::make_mut(&mut s.project).item_mut(ItemId(1)).map(|i| &mut i.kind) {
            f.missing = missing;
        }
        add_to_render_queue(&mut s);
        assert_eq!(saved(&s), before);
    }
    // Colour labels and footage markers only show things.
    s.edit("label", None, |p, _| {
        let l = p.comp_mut(COMP).unwrap().layer_mut(CLIP).unwrap();
        l.props.find_group_mut(82).unwrap().label = Some(effectcraft_color::Label::Yellow);
        if let Some(effectcraft_project::ItemKind::Footage(f)) = p.item_mut(ItemId(1)).map(|i| &mut i.kind) {
            f.markers.push(effectcraft_project::Marker::default());
        }
        Ok(())
    })
    .unwrap();
    assert_eq!(saved(&s), before);
    // Expressions find effects by name: renaming the effect above the Roto Brush is a change for it.
    s.edit("rename", None, |p, _| {
        p.comp_mut(COMP).unwrap().layer_mut(CLIP).unwrap().props.find_group_mut(82).unwrap().name = "Soft".into();
        Ok(())
    })
    .unwrap();
    assert_eq!(saved(&s)[..2], before[..2]);
    assert_eq!(saved(&s)[2].0, "");
    s.execute_checked("edit.undo", json!({})).unwrap();
    assert_eq!(saved(&s), before);

    // A real change still clears them.
    s.execute_checked("file.interpretFootage", json!({"items": [1], "invertAlpha": true})).unwrap();
    assert!(saved(&s).iter().all(|(data, _)| data.is_empty()));
}

/// Footage going offline (or coming back) is an observation, not an edit: the next edit keeps
/// every analysis (#3534).
#[test]
fn offline_footage_keeps_analyses() {
    let mut s = open(ANALYSED_0_24);
    let before = saved(&s);
    let missing = |s: &Session| matches!(&s.project.item(ItemId(1)).unwrap().kind, effectcraft_project::ItemKind::Footage(f) if f.missing);
    // The fixture's footage path doesn't exist here: the check marks it missing.
    let r = s.execute_checked("footage.check", json!({"wait": true})).unwrap();
    assert_eq!(r["missing"], 1, "{r}");
    assert!(missing(&s));
    add_to_render_queue(&mut s);
    assert_eq!(saved(&s), before);

    // Saved and reopened while offline, then back online.
    let mut s = open(&s.project.to_json());
    assert!(missing(&s));
    add_to_render_queue(&mut s);
    assert_eq!(saved(&s), before);
    if let Some(effectcraft_project::ItemKind::Footage(f)) = std::sync::Arc::make_mut(&mut s.project).item_mut(ItemId(1)).map(|i| &mut i.kind) {
        f.missing = false;
    }
    add_to_render_queue(&mut s);
    assert_eq!(saved(&s), before);

    // A real change while offline still clears them.
    s.execute_checked("file.interpretFootage", json!({"items": [1], "invertAlpha": true})).unwrap();
    assert!(saved(&s).iter().all(|(data, _)| data.is_empty()));
}

/// A key 0.24.1 saved while the footage was offline (it hashed the availability) matches too,
/// online or offline. 0.24.1 gave the Roto Brush this Input Key when the fixture's footage went
/// offline and an edit cleared the other two analyses.
#[test]
fn keys_saved_by_0_24_while_offline_still_match() {
    const ROTO_INPUT_0_24_OFFLINE: &str = "6183fdd46b514259";
    let mut s = open(ANALYSED_0_24);
    s.edit("offline", None, |p, _| {
        if let Some(effectcraft_project::ItemKind::Footage(f)) = p.item_mut(ItemId(1)).map(|i| &mut i.kind) {
            f.missing = true;
        }
        let l = p.comp_mut(COMP).unwrap().layer_mut(CLIP).unwrap();
        // What 0.24.1's edit cleared then.
        use effectcraft_effects::camera_tracker::{AVERAGE_ERROR, METHOD_USED, SOLVE, SOLVE_KEY};
        for (uid, id) in
            [(WARP, ANALYSIS), (WARP, ANALYSIS_KEY), (TRACKER, SOLVE), (TRACKER, SOLVE_KEY), (TRACKER, METHOD_USED), (TRACKER, TRACKS), (TRACKER, TRACKS_KEY)]
        {
            l.props.find_group_mut(uid).unwrap().prop_mut(id).unwrap().value = Value::Str(String::new());
        }
        l.props.find_group_mut(TRACKER).unwrap().prop_mut(AVERAGE_ERROR).unwrap().value = Value::Scalar(0.0);
        let g = l.props.find_group_mut(ROTO).unwrap();
        g.get_mut(INPUT_KEY).unwrap().value = Value::Str(ROTO_INPUT_0_24_OFFLINE.into());
        Ok(())
    })
    .unwrap();
    let roto = |s: &Session| saved(s)[2].clone();
    assert_eq!(roto(&s), ("saved frozen".into(), ROTO_INPUT_0_24_OFFLINE.into()));
    for missing in [true, false] {
        if let Some(effectcraft_project::ItemKind::Footage(f)) = std::sync::Arc::make_mut(&mut s.project).item_mut(ItemId(1)).map(|i| &mut i.kind) {
            f.missing = missing;
        }
        add_to_render_queue(&mut s);
        assert_eq!(roto(&s), ("saved frozen".into(), ROTO_INPUT_0_24_OFFLINE.into()));
    }
}

/// Expressions seed `random` and `wiggle` with the property's uid: a Time Remap with an expression
/// keys its uid (a duplicated layer gets new uids), one without doesn't.
#[test]
fn an_expression_keys_its_property_uid() {
    let s = open(ANALYSED_0_24);
    let layer = s.project.comp(COMP).unwrap().layer(CLIP).unwrap().clone();
    let text = |l: &effectcraft_project::Layer| crate::analysis::frames_key::signature_text(&s.project, COMP, l);
    let renumbered = |l: &effectcraft_project::Layer| {
        let mut l = l.clone();
        l.props.get_mut("timeRemap").unwrap().uid += 1000;
        l
    };
    assert_eq!(text(&renumbered(&layer)), text(&layer));
    let mut with_expr = layer.clone();
    with_expr.props.get_mut("timeRemap").unwrap().expr =
        Some(effectcraft_project::Expression { text: "seedRandom(0, true); random(0, 1)".into(), enabled: true });
    assert_ne!(text(&renumbered(&with_expr)), text(&with_expr));
}

/// Non-default values of the types the key writes are written as their fixed words (#3536).
#[test]
fn nested_values_are_written_as_fixed_words() {
    use effectcraft_project::{
        AlphaMode, CineonUnits, FieldOrder, FootageKind, GroupKind, ItemKind, LayerSource, MaskMode, MaskMotionBlur, Solid, SourceLayer,
    };
    let mut s = open(ANALYSED_0_24);
    let p = std::sync::Arc::make_mut(&mut s.project);
    if let Some(ItemKind::Footage(f)) = p.item_mut(ItemId(1)).map(|i| &mut i.kind) {
        f.kind = FootageKind::Sequence;
        f.sequence = vec!["a_0001.png".into(), "a_0002.png".into()];
        f.alpha = AlphaMode::Premultiplied;
        f.premul_color = [0.5, 0.25, 1.0];
        f.fields = FieldOrder::UpperFirst;
        f.cineon.units = CineonUnits::Float;
        f.cineon.log_conversion = true;
        f.color_profile = Some(effectcraft_color::ColorSpace::DisplayP3);
        f.layer = Some(SourceLayer { index: 3, name: "Sky".into(), layer_size: true, embedded: Some("id-7".into()), placed: true });
        f.native_rate = Some(effectcraft_time::FrameRate { num: 30000, den: 1001 });
        f.start_timecode = Some(42);
        f.data = Some("{\"k\":1}".into());
    }
    let layer = p.comp(COMP).unwrap().layer(CLIP).unwrap().clone();
    let text = crate::analysis::frames_key::signature_text(p, COMP, &layer);
    let footage = text.split(";in=").next().unwrap();
    assert_eq!(
        footage,
        r#"frames/1;footage=1;footage;path="/tmp/effectcraft-3456-shake.mp4";kind=sequence;w=160;h=120;par=1.0;rate=12/1;nativeRate{rate=30000/1001;};duration=254016000000;video=true;audio=false;alpha=premultiplied;matte=[0.5, 0.25, 1.0];loop=1;codec="H.264 (High)";frames=2;file="a_0001.png";file="a_0002.png";profile{p3;};layer{index=3;layerSize=true;embedded{id="id-7";};placed=true;};fields=upper;invertAlpha=false;linearLight=false;preserveRgb=false;cineon;log=true;points=[0.0, 1023.0, 95.0, 685.0, 1.7, 20.0];units=float;data{text="{\"k\":1}";};page=0;alphabetical=false;startTimecode{frame=42;};fileTimecode=none;placedPage=false"#
    );

    let solid = p.add_item("Solid", Default::default(), None, ItemKind::Solid(Solid { color: [1.0, 0.5, 0.0], width: 64, height: 48, pixel_aspect: 2.0 }));
    let mut on_solid = layer.clone();
    on_solid.source = LayerSource::Solid { item: solid };
    let text = crate::analysis::frames_key::signature_text(p, COMP, &on_solid);
    assert_eq!(text.split(";in=").next().unwrap(), format!("frames/1;solid={};solid;color=[1.0, 0.5, 0.0];w=64;h=48;par=2.0", solid.0));

    // Every mask mode and motion blur setting gives its own Input Key.
    let mask = layer.masks().unwrap().groups().next().unwrap().uid;
    let mut keys = std::collections::BTreeSet::new();
    for mode in MaskMode::ALL {
        for blur in [MaskMotionBlur::SameAsLayer, MaskMotionBlur::On, MaskMotionBlur::Off] {
            let mut l = layer.clone();
            if let GroupKind::Mask { mode: m, motion_blur, .. } = &mut l.props.find_group_mut(mask).unwrap().kind {
                (*m, *motion_blur) = (mode, blur);
            }
            keys.insert(crate::analysis::frames_key::input_key(p, COMP, &l, ROTO));
        }
    }
    assert_eq!(keys.len(), MaskMode::ALL.len() * 3);
}

/// [`ANALYSED_0_24`] with its clip as Rec. 2100 HLG footage that Tone Map HDR to SDR is on for,
/// as HLG imports, in a project with an sRGB working space.
fn hlg_0_24() -> String {
    let json = ANALYSED_0_24.replacen(r#""color_profile":"Rec709""#, r#""color_profile":"Rec2100Hlg","tone_map_hdr":true"#, 1).replacen(
        r#""working_space":null"#,
        r#""working_space":"Srgb""#,
        1,
    );
    assert!(json.contains(r#""tone_map_hdr":true"#) && json.contains(r#""working_space":"Srgb""#));
    json
}

fn clip_footage(p: &mut Project) -> &mut Footage {
    match p.item_mut(ItemId(1)).map(|i| &mut i.kind) {
        Some(ItemKind::Footage(f)) => f,
        _ => panic!("the clip is footage"),
    }
}

/// Interpret Footage ▸ Tone Map HDR to SDR is keyed as the conversion it makes, and only while it
/// makes one. Footage it makes none for (an HDR output with a working space, Preserve RGB, another
/// profile) has the key it has with the switch off, as every project from before the switch has:
/// 0.24's keys are kept for it, and dropped while it converts (those releases converted as with it
/// off).
#[test]
fn tone_map_hdr_is_keyed_as_the_conversion_it_makes() {
    use crate::analysis::frames_key::{legacy, signature_text};
    let keys = |p: &Project| {
        let layer = p.comp(COMP).unwrap().layer(CLIP).unwrap();
        (signature_text(p, COMP, layer), legacy::signatures(p, COMP, layer))
    };
    let hlg = open(&hlg_0_24()).project.as_ref().clone();
    let with = |edit: fn(&mut Project)| {
        let mut p = hlg.clone();
        edit(&mut p);
        p
    };
    // It converts: with an SDR working space and output, and unmanaged.
    for p in [hlg.clone(), with(|p| p.settings.working_space = None)] {
        let (text, legacy) = keys(&p);
        assert!(text.contains(";preserveRgb=false;toneMapHdr{"), "{text}");
        assert!(legacy.is_empty(), "{legacy:?}");
    }
    // Into another working space: another conversion.
    assert_ne!(keys(&hlg).0, keys(&with(|p| p.settings.working_space = Some(ColorSpace::Rec709))).0);
    let no_conversion: [fn(&mut Project); 4] = [
        |p| p.settings.output_space = Some(ColorSpace::Rec2100Hlg),
        |p| p.settings.output_space = Some(ColorSpace::Rec2100Pq),
        |p| clip_footage(p).preserve_rgb = true,
        |p| clip_footage(p).color_profile = Some(ColorSpace::Rec709),
    ];
    for edit in no_conversion {
        let on = with(edit);
        let mut off = on.clone();
        clip_footage(&mut off).tone_map_hdr = false;
        let (text, legacy) = keys(&on);
        assert!(!text.contains("toneMapHdr") && !legacy.is_empty(), "{text}");
        assert_eq!(keys(&on), keys(&off));
    }
}

/// Tone-mapped HLG footage in a precomp, at any depth, gives the precomp other frames than 0.24
/// rendered: none of 0.24's keys is kept for the precomp layer while the footage converts, and
/// they are while it doesn't.
#[test]
fn a_precomp_of_tone_mapped_footage_keeps_no_legacy_key() {
    use crate::analysis::frames_key::legacy;
    use effectcraft_project::LayerSource;
    let mut s = open(&hlg_0_24());
    for _ in 0..2 {
        s.execute_checked("layer.precompose", json!({"layers": [CLIP.0], "mode": "leave"})).unwrap();
    }
    let mut p = (*s.project).clone();
    let signatures = |p: &Project| legacy::signatures(p, COMP, p.comp(COMP).unwrap().layer(CLIP).unwrap());
    let LayerSource::Comp { item: outer } = p.comp(COMP).unwrap().layer(CLIP).unwrap().source else { panic!("a precomp layer") };
    assert!(p.comp(outer).unwrap().layers.iter().all(|l| matches!(l.source, LayerSource::Comp { .. })), "the footage two precomps down");
    assert!(signatures(&p).is_empty(), "{:?}", signatures(&p));
    clip_footage(&mut p).tone_map_hdr = false;
    assert!(!signatures(&p).is_empty());
}

/// Analysed with an SDR output, tone-mapped HLG footage gives the effects other frames when only
/// the output space changes to Rec. 2100 HLG (the footage converts as scene light then): the
/// analyses are cleared, and undo brings them back. Another SDR output keeps them, and so does
/// an HDR output for footage the switch is off for, whose conversion doesn't depend on it.
#[test]
fn an_hdr_output_space_clears_analyses_of_tone_mapped_footage() {
    let mut s = open(&hlg_0_24());
    analyse_again(&mut s);
    let before = saved(&s);
    assert!(before.iter().all(|(data, key)| !data.is_empty() && !key.is_empty()), "{before:?}");
    s.execute_checked("file.projectSettings", json!({"outputSpace": "rec709"})).unwrap();
    assert_eq!(saved(&s), before);
    s.execute_checked("file.projectSettings", json!({"outputSpace": "rec2100hlg"})).unwrap();
    assert!(saved(&s).iter().all(|(data, _)| data.is_empty()), "{:?}", saved(&s));
    s.execute_checked("edit.undo", json!({})).unwrap();
    assert_eq!(saved(&s), before);

    s.execute_checked("file.interpretFootage", json!({"items": [1], "toneMapHdr": false})).unwrap();
    analyse_again(&mut s);
    let before = saved(&s);
    assert!(before.iter().all(|(data, _)| !data.is_empty()), "{before:?}");
    s.execute_checked("file.projectSettings", json!({"outputSpace": "rec2100hlg"})).unwrap();
    assert_eq!(saved(&s), before);
}
