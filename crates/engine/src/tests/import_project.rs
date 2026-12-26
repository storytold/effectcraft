//! File ▸ Import ▸ EffectCraft Project: another project merges into the open one with fresh ids,
//! its references intact, in one undo step.

use std::collections::HashSet;

use effectcraft_project::{Footage, FootageKind, ItemId, ItemKind, LayerSource, Project};
use serde_json::json;

use super::out_dir;
use crate::Session;

/// Every item, layer and property uid of `p` (they share one counter).
fn all_ids(p: &Project) -> Vec<u64> {
    let mut v = vec![];
    for (id, it) in &p.items {
        v.push(id.0);
        if let ItemKind::Comp(c) = &it.kind {
            for l in &c.layers {
                v.push(l.id.0);
                fn uids(g: &effectcraft_project::PropGroup, v: &mut Vec<u64>) {
                    v.push(g.uid);
                    for c in &g.children {
                        match c {
                            effectcraft_project::Node::Prop(p) => v.push(p.uid),
                            effectcraft_project::Node::Group(g) => uids(g, v),
                        }
                    }
                }
                uids(&l.props, &mut v);
            }
        }
    }
    v
}

/// A project with "Main" nesting "Inner" under a parented null, a data file next to it by a
/// relative path and a footage file that's gone. Saved as `<dir>/Library Card.ecproj`.
fn source_project(dir: &std::path::Path) -> String {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Inner", "width": 64, "height": 64, "frameRate": 30, "duration": 2})).unwrap();
    let inner = s.active_comp_id().unwrap();
    s.execute("layer.newSolid", json!({"name": "Fill", "color": "#ff0000"})).unwrap();
    s.execute("comp.new", json!({"name": "Main", "width": 64, "height": 64, "frameRate": 30, "duration": 2})).unwrap();
    let main = s.active_comp_id().unwrap();
    let nest = s.execute("layer.addItem", json!({"comp": main.0, "item": inner.0, "time": 0.0})).unwrap()["layer"].as_u64().unwrap();
    let rig = s.execute("layer.newNull", json!({"name": "Rig"})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.setParent", json!({"layers": [nest], "parent": rig})).unwrap();
    std::fs::write(dir.join("data.json"), b"{\"v\": 1}").unwrap();
    let p = std::sync::Arc::make_mut(&mut s.project);
    p.add_item("data.json", Default::default(), None, ItemKind::Footage(Footage { path: "data.json".into(), kind: FootageKind::Data, ..Default::default() }));
    p.add_item(
        "gone.mov",
        Default::default(),
        None,
        ItemKind::Footage(Footage { path: "/offline/gone.mov".into(), kind: FootageKind::Video, ..Default::default() }),
    );
    let path = dir.join("Library Card.ecproj").to_string_lossy().to_string();
    s.execute("file.saveAs", json!({"path": path})).unwrap();
    path
}

#[test]
fn import_project_preserves_a_frozen_object_matte_across_new_ids_and_reopen() {
    check_imported_object_matte("identical", false, false, false);
}

#[test]
fn import_project_clears_the_object_matte_when_the_input_roto_freeze_is_discarded() {
    check_imported_object_matte("discarded-roto", true, false, false);
}

#[test]
fn import_project_discards_a_footage_matte_when_media_identity_cannot_be_verified() {
    check_imported_object_matte("replaced", false, true, false);
    check_imported_object_matte("legacy", false, false, true);
}

fn check_imported_object_matte(case: &str, with_roto_brush: bool, replaced_media: bool, legacy: bool) {
    use effectcraft_effects::{
        object_matte as om,
        roto::{self, FROZEN, FrozenCache, INPUT_KEY},
    };
    use effectcraft_keyframe::Value;
    use effectcraft_project::LayerId;
    use sha2::{Digest, Sha256};

    let dir = out_dir(&format!("import-project-frozen-object-matte-{case}"));
    let width = 18;
    let height = 12;
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Matte template", "width": width, "height": height, "frameRate": 25, "duration": 1})).unwrap();
    let comp = s.active_comp_id().unwrap();
    let footage = [1u8; 32];
    std::fs::write(dir.join("clip.mov"), footage).unwrap();
    let item = std::sync::Arc::make_mut(&mut s.project).add_item(
        "Source",
        Default::default(),
        None,
        ItemKind::Footage(Footage { path: "clip.mov".into(), kind: FootageKind::Video, width: width as u32, height: height as u32, ..Default::default() }),
    );
    let layer = LayerId(s.execute("layer.addItem", json!({"item": item.0, "time": 0.0})).unwrap()["layer"].as_u64().unwrap());
    if with_roto_brush {
        s.execute("roto.stroke", json!({"layer": layer.0, "points": [[7, 6]], "radius": 3})).unwrap();
        let c = s.project.comp(comp).unwrap();
        let l = c.layer(layer).unwrap();
        let brush = l.effects().unwrap().groups().find(|g| crate::roto::is_roto(g)).unwrap();
        let uid = brush.uid;
        let params = crate::roto::params_static(brush);
        let key = roto::frozen_key(&params, crate::roto::layer_size(&s.project, c, l), c.frame_rate.as_f64());
        let mut cache = FrozenCache { key, size: [width, height], ..Default::default() };
        cache.frames.insert(0, roto::freeze_frame(&vec![1.0; width * height], &[]));
        let brush = std::sync::Arc::make_mut(&mut s.project).comp_mut(comp).unwrap().layer_mut(layer).unwrap().props.find_group_mut(uid).unwrap();
        brush.get_mut(FROZEN).unwrap().value = Value::Str(cache.to_json());
    }
    let effect = s.execute("objectMatte.apply", json!({"layer": layer.0, "point": [7, 6]})).unwrap()["effect"].as_u64().unwrap();
    let c = s.project.comp(comp).unwrap();
    let l = c.layer(layer).unwrap();
    let g = l.props.find_group(effect).unwrap();
    let params = crate::roto::params_static(g);
    let old_input = params.get(INPUT_KEY).unwrap().clone();
    let old_source = l.source.item().unwrap();
    let layer_size = crate::roto::layer_size(&s.project, c, l);
    let fps = c.frame_rate.as_f64();
    let alpha: Vec<_> = (0..width * height).map(|i| if i % width < width / 2 { 1.0 } else { 0.0 }).collect();
    let mut frozen = FrozenCache { key: om::frozen_key(&params, layer_size, fps, None), size: [width, height], ..Default::default() };
    if !legacy {
        let mut media = Sha256::new();
        media.update(1u64.to_le_bytes()); // One file in this source.
        media.update(Sha256::digest(footage));
        frozen.media_fingerprint = Some(format!("{:x}", media.finalize()));
    }
    frozen.frames.insert(0, roto::freeze_frame(&alpha, &[]));
    let group = std::sync::Arc::make_mut(&mut s.project).comp_mut(comp).unwrap().layer_mut(layer).unwrap().props.find_group_mut(effect).unwrap();
    group.get_mut(FROZEN).unwrap().value = Value::Str(frozen.to_json());
    let source_params = crate::roto::params_static(group);
    assert_eq!(om::frozen_alpha(&source_params, layer_size, fps, 0, width, height, None), Some(alpha.clone()));
    let source = dir.join("Source.ecproj").to_string_lossy().into_owned();
    s.execute("file.saveAs", json!({"path": source})).unwrap();
    if replaced_media {
        // Same length, same path, same saved metadata, different bytes.
        std::fs::write(dir.join("clip.mov"), [2u8; 32]).unwrap();
    }

    let mut destination = Session::default();
    destination.execute("comp.new", json!({"name": "Destination"})).unwrap();
    let imported = destination.execute("file.importProject", json!({"path": source})).unwrap();
    let comp = ItemId(imported["primaryComp"].as_u64().unwrap());
    assert_eq!(imported["missingMedia"], json!([]));
    if with_roto_brush || replaced_media || legacy {
        let l = &destination.project.comp(comp).unwrap().layers[0];
        let matte = l.effects().unwrap().groups().find(|g| g.match_id == om::ID).unwrap();
        assert_eq!(matte.get(FROZEN).unwrap().value, Value::Str(String::new()));
        assert_eq!(matte.get(INPUT_KEY).unwrap().value, Value::Str(crate::roto::input_key(&destination.project, comp, l, matte.uid)));
        assert!(destination.roto_pending.contains(&(comp, l.id, matte.uid)));
        return;
    }
    assert!(destination.roto_pending.is_empty(), "the imported freeze needs no propagation");
    let path = dir.join("Destination.ecproj").to_string_lossy().into_owned();
    destination.execute("file.saveAs", json!({"path": path})).unwrap();

    let mut reopened = Session::default();
    reopened.execute("file.open", json!({"path": path})).unwrap();
    let c = reopened.project.comp(comp).unwrap();
    let l = &c.layers[0];
    assert_ne!(l.id, layer);
    assert_ne!(l.source.item(), Some(old_source));
    let effect = l.effects().unwrap().groups().find(|g| g.match_id == om::ID).unwrap();
    let params = crate::roto::params_static(effect);
    assert_ne!(params.get(INPUT_KEY), Some(&old_input));
    assert_eq!(om::frozen_alpha(&params, layer_size, fps, 0, width, height, None), Some(alpha));

    let (layer, effect) = (l.id, effect.uid);
    assert!(crate::roto::imported_freeze_matches(&reopened.project, comp, layer, effect));
    // A payload can still be present when an earlier sync changes its input. It must stay queued.
    let mut changed = (*reopened.project).clone();
    changed.comp_mut(comp).unwrap().layer_mut(layer).unwrap().stretch = 200.0;
    assert!(!crate::roto::imported_freeze_matches(&changed, comp, layer, effect));
}

#[test]
fn import_discards_a_frozen_object_matte_if_its_nested_input_changes() {
    use effectcraft_effects::{
        object_matte as om,
        roto::{self, FROZEN, FrozenCache},
    };
    use effectcraft_keyframe::Value;
    use effectcraft_project::LayerId;

    let (width, height) = (18, 12);
    let alpha: Vec<_> = (0..width * height).map(|i| if i % width < width / 2 { 1.0 } else { 0.0 }).collect();
    for (case, switches, through_effect, guide, changes_nested_input) in [
        ("unchanged", None, false, false, false),
        ("changed", Some((true, true)), false, false, true),
        ("effects-off", Some((false, true)), false, false, false),
        ("effect-disabled", Some((true, false)), false, false, false),
        ("read-by-set-channels", Some((true, true)), true, false, true),
        ("ignored-guide", Some((true, true)), true, true, false),
        ("sample-image-guide", Some((true, true)), true, true, true),
        ("sample-image-parent", Some((true, true)), true, true, true),
    ] {
        let dir = out_dir(&format!("import-frozen-{case}-precomp"));
        let mut s = Session::default();
        let mut make_comp = |name: &str| {
            s.execute("comp.new", json!({"name": name, "width": width, "height": height, "frameRate": 25, "duration": 1})).unwrap();
            s.active_comp_id().unwrap()
        };
        // The frozen outer layer's comp comes before its sources in ID order.
        let outer = make_comp("Outer");
        let middle = make_comp("Middle");
        let inner = make_comp("Inner");
        let solid = LayerId(s.execute("layer.newSolid", json!({"name": "Solid", "color": "#ff0000"})).unwrap()["layer"].as_u64().unwrap());
        if let Some((effects_on, brush_enabled)) = switches {
            s.execute("roto.stroke", json!({"layer": solid.0, "points": [[7, 6]], "radius": 3})).unwrap();
            let comp = s.project.comp(inner).unwrap();
            let layer = comp.layer(solid).unwrap();
            let brush = layer.effects().unwrap().groups().find(|g| crate::roto::is_roto(g)).unwrap();
            let uid = brush.uid;
            let key = roto::frozen_key(&crate::roto::params_static(brush), [width as f64, height as f64], 25.0);
            let mut cache = FrozenCache { key, size: [width, height], ..Default::default() };
            cache.frames.insert(0, roto::freeze_frame(&alpha, &[]));
            let layer = std::sync::Arc::make_mut(&mut s.project).comp_mut(inner).unwrap().layer_mut(solid).unwrap();
            layer.switches.effects = effects_on;
            layer.switches.guide = guide;
            let brush = layer.props.find_group_mut(uid).unwrap();
            brush.enabled = brush_enabled;
            brush.get_mut(FROZEN).unwrap().value = Value::Str(cache.to_json());
        }
        if case.starts_with("sample-image-") {
            let reader = LayerId(s.execute("layer.newSolid", json!({"name": "Reads guide"})).unwrap()["layer"].as_u64().unwrap());
            let (reads, prop, text) = if case == "sample-image-parent" {
                let parent = s.execute("layer.newNull", json!({"name": "Parent"})).unwrap()["layer"].as_u64().unwrap();
                s.execute("layer.setParent", json!({"layers": [reader.0], "parent": parent})).unwrap();
                (LayerId(parent), "transform/position", "[thisComp.layer('Solid')['sample' + 'Image']([7, 6])[3] * 10, 0, 0]")
            } else {
                (reader, "transform/opacity", "thisComp.layer('Solid').sampleImage([7, 6])[3] * 100")
            };
            let reads = std::sync::Arc::make_mut(&mut s.project).comp_mut(inner).unwrap().layer_mut(reads).unwrap();
            reads.props.prop_mut(prop).unwrap().expr = Some(effectcraft_project::Expression { text: text.into(), enabled: true });
        }
        s.open_comp(middle);
        s.execute("layer.addItem", json!({"item": inner.0, "time": 0.0})).unwrap();
        s.open_comp(outer);
        let source_layer = LayerId(s.execute("layer.addItem", json!({"item": middle.0, "time": 0.0})).unwrap()["layer"].as_u64().unwrap());
        let layer = if through_effect {
            let target = LayerId(s.execute("layer.newSolid", json!({"name": "Receives new alpha"})).unwrap()["layer"].as_u64().unwrap());
            let set_channels = s.execute("effect.apply", json!({"layer": target.0, "effect": "Set Channels"})).unwrap()["effects"][0].as_u64().unwrap();
            let layer = std::sync::Arc::make_mut(&mut s.project).comp_mut(outer).unwrap().layer_mut(target).unwrap();
            let group = layer.props.find_group_mut(set_channels).unwrap();
            group.get_mut("sourceLayer4").unwrap().value = Value::Layer(Some(source_layer.0));
            group.get_mut("sourceLayer4Source").unwrap().value = Value::Enum(2);
            target
        } else {
            source_layer
        };
        let effect = s.execute("objectMatte.apply", json!({"layer": layer.0, "point": [7, 6]})).unwrap()["effect"].as_u64().unwrap();
        let g = s.project.comp(outer).unwrap().layer(layer).unwrap().props.find_group(effect).unwrap();
        let key = om::frozen_key(&crate::roto::params_static(g), [width as f64, height as f64], 25.0, None);
        let mut cache = FrozenCache { key, size: [width, height], ..Default::default() };
        cache.frames.insert(0, roto::freeze_frame(&alpha, &[]));
        let g = std::sync::Arc::make_mut(&mut s.project).comp_mut(outer).unwrap().layer_mut(layer).unwrap().props.find_group_mut(effect).unwrap();
        g.get_mut(FROZEN).unwrap().value = Value::Str(cache.to_json());
        let path = dir.join("Source.ecproj");
        s.execute("file.saveAs", json!({"path": path})).unwrap();

        let mut destination = Session::default();
        destination.execute("comp.new", json!({"name": "Destination"})).unwrap();
        let imported = destination.execute("file.importProject", json!({"path": path})).unwrap();
        let comp = ItemId(imported["primaryComp"].as_u64().unwrap());
        let outer = destination.project.comp(comp).unwrap();
        let (layer, matte) = outer.layers.iter().find_map(|l| l.effects()?.groups().find(|g| g.match_id == om::ID).map(|g| (l, g))).unwrap();
        if switches.is_some() {
            let nested = outer
                .layers
                .iter()
                .find_map(|l| match l.source {
                    LayerSource::Comp { item } => Some(item),
                    _ => None,
                })
                .unwrap();
            let middle = destination.project.comp(nested).unwrap();
            let inner = destination.project.comp(middle.layers[0].source.item().unwrap()).unwrap();
            let brush = inner.layers.iter().filter_map(|l| l.effects()).flat_map(|fx| fx.groups()).find(|g| crate::roto::is_roto(g)).unwrap();
            assert_eq!(brush.get(FROZEN).unwrap().value, Value::Str(String::new()), "{case}: the inner freeze is cleared on import");
        }
        let params = crate::roto::params_static(matte);
        let actual = om::frozen_alpha(&params, [width as f64, height as f64], 25.0, 0, width, height, None);
        assert_eq!(destination.roto_pending.contains(&(comp, layer.id, matte.uid)), changes_nested_input);
        assert_eq!(actual, (!changes_nested_input).then(|| alpha.clone()), "only a freeze whose precomp changed is discarded");
    }
}

#[test]
fn import_project_merges_with_fresh_ids_and_one_undo() {
    let dir = out_dir("import-project");
    let path = source_project(&dir);

    let mut t = Session::default();
    t.execute("comp.new", json!({"name": "Show", "width": 64, "height": 64, "frameRate": 30, "duration": 2})).unwrap();
    t.execute("layer.newSolid", json!({"name": "Back", "color": "#00ff00"})).unwrap();
    let before = t.project.items.len();
    let before_ids: HashSet<u64> = all_ids(&t.project).into_iter().collect();

    let r = t.execute("file.importProject", json!({"path": path})).unwrap();
    let folder = ItemId(r["folder"].as_u64().unwrap());
    assert_eq!(t.project.item(folder).unwrap().name, "Library Card.ecproj");
    // Inner, Main, the Solids folder and its solid, two footage items, and the new folder.
    assert_eq!(t.project.items.len(), before + 7);
    let imported: Vec<ItemId> = r["items"].as_array().unwrap().iter().map(|v| ItemId(v.as_u64().unwrap())).collect();
    // Everything lands in the folder (the Solids folder keeps its solid).
    let top = |mut id: ItemId| {
        while let Some(up) = t.project.item(id).and_then(|i| i.parent).filter(|p| *p != folder) {
            id = up;
        }
        t.project.item(id).and_then(|i| i.parent)
    };
    assert!(imported.iter().all(|id| top(*id) == Some(folder)), "everything lands in the folder");

    // No id is taken twice, and none of the open project's ids moved.
    let ids = all_ids(&t.project);
    let unique: HashSet<u64> = ids.iter().copied().collect();
    assert_eq!(ids.len(), unique.len(), "ids collide");
    assert!(before_ids.is_subset(&unique));
    assert!(t.project.next_id > *ids.iter().max().unwrap());

    // References follow the new ids: Main nests the imported Inner, under the imported null.
    let main = ItemId(r["primaryComp"].as_u64().unwrap());
    assert_eq!(t.project.item(main).unwrap().name, "Main");
    assert_eq!(r["rootComps"], json!([main.0]));
    let comp = t.project.comp(main).unwrap();
    let nest = comp.layers.iter().find(|l| matches!(l.source, LayerSource::Comp { .. })).unwrap();
    let LayerSource::Comp { item } = nest.source else { panic!("a precomp layer") };
    assert_eq!(t.project.item(item).unwrap().name, "Inner");
    assert!(imported.contains(&item));
    let parent = nest.parent.unwrap();
    assert_eq!(comp.layer(parent).unwrap().name, "Rig");

    // A relative footage path resolves next to the imported project; a missing one is reported.
    let data = t.project.items.values().find(|i| i.name == "data.json").unwrap();
    let ItemKind::Footage(f) = &data.kind else { panic!("footage") };
    assert_eq!(std::fs::canonicalize(&f.path).unwrap(), std::fs::canonicalize(dir.join("data.json")).unwrap());
    assert_eq!(r["missingMedia"], json!(["/offline/gone.mov"]));

    // One undo step removes all of it; redo brings it back.
    t.execute("edit.undo", json!({})).unwrap();
    assert_eq!(t.project.items.len(), before);
    t.execute("edit.redo", json!({})).unwrap();
    assert_eq!(t.project.items.len(), before + 7);

    // Importing again keeps the copies apart, and File ▸ Import routes .ecproj here.
    let r2 = t.execute("file.import", json!({"paths": [path]})).unwrap();
    let again = &r2["projects"][0];
    assert_ne!(again["primaryComp"], r["primaryComp"]);
    assert!(r2["items"].as_array().unwrap().is_empty(), "a project is not footage");
    let ids = all_ids(&t.project);
    assert_eq!(ids.len(), ids.iter().copied().collect::<HashSet<_>>().len());
}

#[test]
fn import_project_rejects_bad_files_and_leaves_the_project() {
    let dir = out_dir("import-project-bad");
    let mut t = Session::default();
    t.execute("comp.new", json!({"name": "Show", "width": 64, "height": 64, "frameRate": 30, "duration": 2})).unwrap();
    let before = t.project.items.len();

    std::fs::write(dir.join("junk.ecproj"), b"not a project").unwrap();
    assert!(t.execute("file.importProject", json!({"path": dir.join("junk.ecproj").to_string_lossy()})).is_err());
    assert!(t.execute("file.importProject", json!({"path": dir.join("absent.ecproj").to_string_lossy()})).is_err());

    // Regression: an id at the top of the range saturated instead of overflowing (opening and
    // importing must not panic), and loading refuses it (#1251).
    let mut p = Project::default();
    let id = p.add_item("Huge", Default::default(), None, ItemKind::Folder);
    let mut it = p.items.remove(&id).unwrap();
    it.id = ItemId(u64::MAX);
    p.items.insert(it.id, it);
    let huge = dir.join("huge.ecproj");
    std::fs::write(&huge, p.to_json()).unwrap();
    assert!(Project::from_json(&p.to_json()).unwrap_err().to_string().contains("ids"));
    let e = t.execute("file.importProject", json!({"path": huge.to_string_lossy()})).unwrap_err();
    assert!(e.to_string().contains("ids"), "{e}");
    assert_eq!(t.project.items.len(), before);
}

/// The import's own bound: the file loads cleanly, but its counter added to the open project's
/// would pass `MAX_NEXT_ID`. The open project is the one without room, and nothing of it changes.
#[test]
fn import_project_checks_the_combined_id_counter() {
    use effectcraft_project::limits::MAX_NEXT_ID;

    let dir = out_dir("import-project-counter");
    let mut p = Project::default();
    p.add_item(
        "Clip",
        Default::default(),
        None,
        ItemKind::Footage(Footage { path: "/offline/clip.mov".into(), kind: FootageKind::Video, ..Default::default() }),
    );
    let file = dir.join("small.ecproj");
    std::fs::write(&file, p.to_json()).unwrap();
    let n = Project::from_json(&p.to_json()).unwrap().next_id;
    assert!(n > 0 && n < 100, "a small file");
    let args = json!({"path": file.to_string_lossy()});

    let mut t = Session::default();
    t.execute("comp.new", json!({"name": "Show", "width": 64, "height": 64, "frameRate": 30, "duration": 2})).unwrap();
    let items = t.project.items.len();

    // One over the bound: refused, with the import's own message, and the session is as it was.
    let over = MAX_NEXT_ID - n + 1;
    std::sync::Arc::make_mut(&mut t.project).next_id = over;
    let paths = format!("{:?}", t.stored_paths);
    let e = t.execute("file.importProject", args.clone()).unwrap_err();
    assert!(e.to_string().contains("out of range") && e.to_string().contains("open project"), "{e}");
    assert_eq!(t.project.next_id, over);
    assert_eq!(t.project.items.len(), items);
    assert_eq!(format!("{:?}", t.stored_paths), paths, "a refused import records no footage path");

    // Exactly at the bound: imported.
    std::sync::Arc::make_mut(&mut t.project).next_id = over - 1;
    t.execute("file.importProject", args).unwrap();
    assert_eq!(t.project.items.len(), items + 2, "the folder and the footage");
    assert!(t.project.next_id <= MAX_NEXT_ID);
}
