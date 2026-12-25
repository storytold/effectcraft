//! M13.7 menu items: File ▸ Watch Folder, Import ▸ Vanishing Point (disabled), Create Nulls From
//! Paths, VR Comp Editor and Help ▸ In-App / Online Tutorials.

use std::sync::Arc;

use serde_json::json;

use super::out_dir;
use crate::Session;
use crate::rq_tests::MockExporter;

#[test]
fn watch_folder_renders_queued_projects_and_writes_status() {
    let dir = out_dir("watch-folder");
    let ex = Arc::new(MockExporter { log: Default::default() });
    // A project with a queued render, and one (in a subfolder) with nothing queued.
    let mut a = Session { exporter: Some(ex.clone()), ..Default::default() };
    a.execute("comp.new", json!({"name": "Shot", "width": 32, "height": 32, "frameRate": 10, "duration": 0.5})).unwrap();
    a.execute("renderQueue.add", json!({})).unwrap();
    let pa = dir.join("a.ecproj");
    a.execute("file.saveAs", json!({"path": pa.to_string_lossy()})).unwrap();
    std::fs::create_dir_all(dir.join("collected")).unwrap();
    let mut b = Session::default();
    b.execute("comp.new", json!({"name": "Idle", "width": 32, "height": 32, "duration": 1})).unwrap();
    let pb = dir.join("collected/b.ecproj");
    b.execute("file.saveAs", json!({"path": pb.to_string_lossy()})).unwrap();

    let mut host = Session { exporter: Some(ex.clone()), ..Default::default() };
    assert!(!host.is_enabled("file.watchFolder.poll"));
    let r = host.execute("file.watchFolder", json!({"folder": dir.to_string_lossy()})).unwrap();
    let done = r["rendered"].as_array().unwrap();
    assert_eq!(done.len(), 2, "{r}");
    assert_eq!(host.state.watch_folder.as_deref(), Some(dir.to_string_lossy().as_ref()));
    let st: serde_json::Value = serde_json::from_slice(&std::fs::read(dir.join("a.ecproj.status.json")).unwrap()).unwrap();
    assert_eq!(st["state"], "done", "{st}");
    assert_eq!(st["items"][0]["comp"], "Shot");
    assert_eq!(st["items"][0]["status"], "Done");
    assert_eq!(ex.log.lock().unwrap().len(), 1);
    let st: serde_json::Value = serde_json::from_slice(&std::fs::read(dir.join("collected/b.ecproj.status.json")).unwrap()).unwrap();
    assert_eq!(st["note"], "nothing queued");
    // Rendered projects are not picked up again; deleting the status file re-renders.
    assert!(host.execute("file.watchFolder.poll", json!({})).unwrap()["rendered"].as_array().unwrap().is_empty());
    std::fs::remove_file(dir.join("a.ecproj.status.json")).unwrap();
    assert_eq!(host.execute("file.watchFolder.poll", json!({})).unwrap()["rendered"].as_array().unwrap().len(), 1);
    assert_eq!(ex.log.lock().unwrap().len(), 2);
    // A broken project fails with a status, not an error.
    std::fs::write(dir.join("broken.ecproj"), b"not a project").unwrap();
    let r = host.execute("file.watchFolder.poll", json!({})).unwrap();
    assert_eq!(r["rendered"][0]["state"], "failed");
    host.execute("file.watchFolder", json!({"stop": true})).unwrap();
    assert!(host.state.watch_folder.is_none());
    assert!(host.execute("file.watchFolder", json!({"folder": "/no/such/folder"})).is_err());
}

#[test]
fn a_watch_folder_render_takes_the_hosts_memory_budget() {
    // #3941: the Watch Folder renders each project in a session of its own, which had no memory
    // reading: its Render Queue caches took the budget for unknown RAM, not the host's.
    use crate::{ExportJob, ExportResult, Exporter};
    use effectcraft_project::render_queue::OutputFormat;
    struct Budgets(std::sync::Mutex<Vec<Option<usize>>>);
    impl Exporter for Budgets {
        fn formats(&self) -> Vec<OutputFormat> {
            OutputFormat::ALL.to_vec()
        }
        fn export(&self, job: &ExportJob, _: &mut dyn FnMut(u64, u64) -> bool) -> Result<ExportResult, String> {
            self.0.lock().unwrap().push(job.caches.map(|c| c.gpu.budget()));
            Ok(ExportResult { path: job.path.to_string(), ..Default::default() })
        }
    }
    let dir = out_dir("watch-folder-budget");
    let ex = Arc::new(Budgets(Default::default()));
    let mut a = Session { exporter: Some(ex.clone()), ..Default::default() };
    a.execute("comp.new", json!({"name": "Shot", "width": 32, "height": 32, "frameRate": 10, "duration": 0.5})).unwrap();
    a.execute("renderQueue.add", json!({})).unwrap();
    a.execute("file.saveAs", json!({"path": dir.join("a.ecproj").to_string_lossy()})).unwrap();

    let mut host = Session { exporter: Some(ex.clone()), ..Default::default() };
    // A 64 GB machine: 46.4 GB with the default reserve.
    host.take_memory_reading(Some(crate::sysinfo::SysMemory { total: 64 << 30, available: 48 << 30 }));
    let budget = host.export_cache_budget();
    assert_ne!(budget as u64, crate::prefs::FALLBACK_MEMORY_BUDGET);
    host.execute("file.watchFolder", json!({"folder": dir.to_string_lossy()})).unwrap();
    host.execute("file.watchFolder", json!({"stop": true})).unwrap();
    assert_eq!(*ex.0.lock().unwrap(), vec![Some(budget)]);
}

#[test]
fn vanishing_point_import_is_disabled_with_a_reason() {
    let mut s = Session::default();
    assert!(!s.is_enabled("file.importVanishingPoint"));
    let spec = crate::commands::find("file.importVanishingPoint").unwrap();
    assert!((spec.enabled)(&s).unwrap_err().contains("public specification"));
    assert!(s.execute("file.importVanishingPoint", json!({})).is_err());
}

/// A comp with a 2D solid at (50, 40) carrying a square mask.
fn masked() -> (Session, u64) {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Paths", "width": 100, "height": 80, "frameRate": 10, "duration": 1})).unwrap();
    let l = s.execute("layer.newSolid", json!({"name": "Plate", "color": "#808080", "width": 40, "height": 40})).unwrap()["layer"].as_u64().unwrap();
    s.execute("mask.new", json!({"layer": l, "vertices": [[0, 0], [40, 0], [40, 40], [0, 40]], "closed": true})).unwrap();
    (s, l)
}

#[test]
fn nulls_follow_points_and_points_follow_nulls() {
    let (mut s, l) = masked();
    s.execute("layer.select", json!({"layers": [l]})).unwrap();
    let r = s.execute("paths.nullsFollowPoints", json!({})).unwrap();
    let nulls: Vec<u64> = r["nulls"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap()).collect();
    assert_eq!(nulls.len(), 4);
    let comp = s.active_comp().unwrap().clone();
    let n2 = comp.layer(effectcraft_project::LayerId(nulls[2])).unwrap();
    assert_eq!(n2.name, "Plate: Mask 1 [3]");
    // Placed on the vertex in comp space (the 40×40 solid is centred at (50, 40)).
    let pos = n2.props.prop("transform/position").unwrap();
    assert_eq!(&pos.value.components()[..2], &[70.0, 60.0]);
    let e = pos.expr.as_ref().unwrap().text.clone();
    assert!(e.contains("thisComp.layer(\"Plate\")") && e.contains(".points()[2]"), "{e}");
    // One undo step.
    assert!(s.undo());
    assert_eq!(s.active_comp().unwrap().layers.len(), 1);

    let r = s.execute("paths.pointsFollowNulls", json!({"layer": l, "path": "masks/#1/path"})).unwrap();
    assert_eq!(r["nulls"].as_array().unwrap().len(), 4);
    let comp = s.active_comp().unwrap().clone();
    let plate = comp.layer(effectcraft_project::LayerId(l)).unwrap();
    let e = plate.props.prop("masks/#1/path").unwrap().expr.as_ref().unwrap().text.clone();
    assert!(e.contains("createPath(pts") && e.contains("\"Plate: Mask 1 [1]\"") && e.contains("fromComp"), "{e}");
    // Not a path → error.
    assert!(s.execute("paths.nullsFollowPoints", json!({"layer": l, "path": "transform/opacity"})).is_err());
}

#[test]
fn trace_path_adds_a_progress_null() {
    let (mut s, l) = masked();
    let r = s.execute("paths.tracePath", json!({"layer": l, "loop": true})).unwrap();
    let n = r["null"].as_u64().unwrap();
    let comp = s.active_comp().unwrap().clone();
    let null = comp.layer(effectcraft_project::LayerId(n)).unwrap();
    let slider = null.props.prop("effects/#1/slider").unwrap();
    assert_eq!(slider.keys.len(), 2);
    assert_eq!(slider.keys[1].value.as_f64(), 100.0);
    assert!(slider.expr.as_ref().unwrap().text.contains("loopOut"));
    assert_eq!(null.props.group("effects/#1").unwrap().name, "Progress");
    assert!(null.props.prop("transform/position").unwrap().expr.as_ref().unwrap().text.contains("pointOnPath(effect(\"Progress\")(\"Slider\") / 100)"));
}

/// A shape layer whose path (a triangle) sits in a group inside another group, every part of their
/// transforms set, so the path is drawn well away from its own coordinates (#5261). Returns the
/// session, the layer and the path property's path.
fn grouped_path() -> (Session, u64, String) {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Paths", "width": 200, "height": 120, "frameRate": 10, "duration": 1})).unwrap();
    let l = s.execute("layer.newShape", json!({"kind": "none", "name": "Shape"})).unwrap()["layer"].as_u64().unwrap();
    let outer = s.execute("layer.addShapeItem", json!({"layer": l, "kind": "group"})).unwrap();
    let inner = s.execute("layer.addShapeItem", json!({"layer": l, "kind": "group", "group": outer["uid"]})).unwrap();
    let item = s.execute("layer.addShapeItem", json!({"layer": l, "kind": "path", "group": inner["uid"]})).unwrap();
    let path = format!("{}/path", item["path"].as_str().unwrap());
    let triangle =
        json!({"vertices": [[0, 0], [30, 0], [30, 20]], "in_tangents": [[0, 0], [0, 0], [0, 0]], "out_tangents": [[0, 0], [0, 0], [0, 0]], "closed": true});
    s.execute("prop.set", json!({"layer": l, "path": path, "value": triangle})).unwrap();
    for (group, parts) in [
        (&outer, vec![("position", json!([10, 20])), ("rotation", json!(-15))]),
        (
            &inner,
            vec![
                ("anchor", json!([5, 5])),
                ("position", json!([50, 0])),
                ("scale", json!([150, 80])),
                ("rotation", json!(30)),
                ("skew", json!(10)),
                ("skewAxis", json!(20)),
            ],
        ),
    ] {
        for (k, v) in parts {
            s.execute("prop.set", json!({"layer": l, "path": format!("{}/transform/{k}", group["path"].as_str().unwrap()), "value": v})).unwrap();
        }
    }
    (s, l, path)
}

/// The vertices of layer `l` where the viewer draws them (comp space).
fn drawn_vertices(s: &Session, l: u64) -> Vec<[f64; 2]> {
    let cid = s.active_comp_id().unwrap();
    let comp = s.project.comp(cid).unwrap();
    let ctx = effectcraft_render::EvalCtx {
        project: &s.project,
        comp_id: cid,
        comp,
        time: s.time(),
        expr: s.expr.as_deref(),
        footage: Some(s.footage.as_ref()),
        property_overrides: &[],
        media_overrides: &[],
        reads: None,
        vector_failure: None,
        proxy: Default::default(),
    };
    crate::viewer::layer_vertices(&ctx, comp.layer(effectcraft_project::LayerId(l)).unwrap())
}

/// Where each null was placed (its stored Position).
fn placed(s: &Session, nulls: &[u64]) -> Vec<[f64; 2]> {
    let comp = s.active_comp().unwrap();
    nulls
        .iter()
        .map(|n| {
            let c = comp.layer(effectcraft_project::LayerId(*n)).unwrap().props.prop("transform/position").unwrap().value.components();
            [c[0], c[1]]
        })
        .collect()
}

fn ids(v: &serde_json::Value) -> Vec<u64> {
    v.as_array().unwrap().iter().map(|x| x.as_u64().unwrap()).collect()
}

fn on(a: &[[f64; 2]], b: &[[f64; 2]]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(p, q)| (p[0] - q[0]).hypot(p[1] - q[1]) < 1e-6)
}

/// Create Nulls From Paths on a shape path inside transformed groups places each null where the
/// vertex is drawn, through the groups' transforms, not at the path's own coordinates as for a
/// mask (#5261). (`crates/host`'s `path_nulls` checks that the rigs' expressions follow the path.)
#[test]
fn path_nulls_go_where_a_grouped_shape_path_is_drawn() {
    for command in ["paths.nullsFollowPoints", "paths.pointsFollowNulls"] {
        let (mut s, l, path) = grouped_path();
        let drawn = drawn_vertices(&s, l);
        assert_eq!(drawn.len(), 3);
        let nulls = ids(&s.execute(command, json!({"layer": l, "path": path})).unwrap()["nulls"]);
        assert!(on(&placed(&s, &nulls), &drawn), "{command}: nulls at {:?}, vertices drawn at {drawn:?}", placed(&s, &nulls));
    }
    let (mut s, l, path) = grouped_path();
    let first = drawn_vertices(&s, l)[0];
    let null = s.execute("paths.tracePath", json!({"layer": l, "path": path})).unwrap()["null"].as_u64().unwrap();
    assert!(on(&placed(&s, &[null]), &[first]), "trace null at {:?}, path starts at {first:?}", placed(&s, &[null]));
}

/// A comp named by `comp` is read at its own time, not at the active comp's: a group that is flat
/// only at the active comp's playhead does not stop the rig of a path in another comp.
#[test]
fn path_nulls_read_the_named_comp_at_its_own_time() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Paths", "width": 200, "height": 120, "frameRate": 10, "duration": 1})).unwrap();
    let l = s.execute("layer.newShape", json!({"kind": "none", "name": "Shape"})).unwrap()["layer"].as_u64().unwrap();
    let group = s.execute("layer.addShapeItem", json!({"layer": l, "kind": "group"})).unwrap();
    let item = s.execute("layer.addShapeItem", json!({"layer": l, "kind": "path", "group": group["uid"]})).unwrap();
    let path = format!("{}/path", item["path"].as_str().unwrap());
    let triangle =
        json!({"vertices": [[0, 0], [30, 0], [30, 20]], "in_tangents": [[0, 0], [0, 0], [0, 0]], "out_tangents": [[0, 0], [0, 0], [0, 0]], "closed": true});
    s.execute("prop.set", json!({"layer": l, "path": path, "value": triangle})).unwrap();
    let scale = format!("{}/transform/scale", group["path"].as_str().unwrap());
    s.execute("prop.addKey", json!({"layer": l, "path": scale, "time": 0.0, "value": [150, 80]})).unwrap();
    s.execute("prop.addKey", json!({"layer": l, "path": scale, "time": 0.5, "value": [0, 80]})).unwrap();
    // "Paths" stays at 0 s, where its group is not flat; the active comp is at 0.5 s.
    s.execute("comp.new", json!({"name": "Other", "width": 200, "height": 120, "frameRate": 10, "duration": 1})).unwrap();
    s.execute("time.set", json!({"time": 0.5})).unwrap();
    for command in ["paths.pointsFollowNulls", "paths.nullsFollowPoints", "paths.tracePath"] {
        s.execute(command, json!({"comp": "Paths", "layer": l, "path": path})).unwrap_or_else(|e| panic!("{command}: {e}"));
    }
}

#[test]
fn vr_comp_editor_turns_the_face_cameras_together() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Scene", "width": 64, "height": 64, "frameRate": 10, "duration": 1})).unwrap();
    s.execute("layer.newSolid", json!({"name": "Wall", "color": "#ff0000"})).unwrap();
    s.execute("comp.vr.createEnvironment", json!({"size": 64})).unwrap();
    let envs = s.execute("comp.vr.environments", json!({})).unwrap();
    assert_eq!(envs.as_array().unwrap().len(), 1, "{envs}");
    let env = &envs[0];
    assert_eq!(env["name"], "Scene VR Output");
    assert_eq!(env["faces"].as_array().unwrap().len(), 6);
    let view = env["view"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect::<Vec<_>>();
    assert!(view.iter().all(|v| v.abs() < 1e-6 || (v - 360.0).abs() < 1e-6), "{view:?}");
    let out = env["output"].as_u64().unwrap();
    let r = s.execute("comp.vr.setView", json!({"comp": out, "pan": 30.0})).unwrap();
    let v = r["view"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect::<Vec<_>>();
    assert!((v[1] - 30.0).abs() < 1e-6 && v[0].abs() < 1e-6 && v[2].abs() < 1e-6, "{v:?}");
    // Every face camera turned: Front by 30° about Y.
    let front = &env["faces"][4];
    let fc = s.project.comp(effectcraft_project::ItemId(front["comp"].as_u64().unwrap())).unwrap();
    let cam = fc.layer(effectcraft_project::LayerId(front["camera"].as_u64().unwrap())).unwrap();
    let o = cam.props.prop("transform/orientation").unwrap().value.components();
    assert!((o[1] - 30.0).abs() < 1e-6, "{o:?}");
    // One undo step back to the start.
    assert!(s.undo());
    let envs = s.execute("comp.vr.environments", json!({})).unwrap();
    assert!(envs[0]["view"][1].as_f64().unwrap().abs() < 1e-6);
    // Round trip of the Euler decomposition.
    for o in [[10.0, 20.0, 30.0], [350.0, 45.0, 5.0], [0.0, 0.0, 270.0]] {
        let m = effectcraft_geom::Mat4::orientation(effectcraft_geom::vec3(o[0], o[1], o[2]));
        let e = crate::commands::vr_editor::euler(m);
        assert!(e.iter().zip(o).all(|(a, b)| (a - b).abs() < 1e-6), "{o:?} → {e:?}");
    }
}

#[test]
fn layer_create_null_path_menu_ops_run_the_paths_commands() {
    let (mut s, l) = masked();
    s.execute("layer.select", json!({"layers": [l]})).unwrap();
    let r = s.execute("layer.create", json!({"op": "nullsFollowing"})).unwrap();
    assert_eq!(r["nulls"].as_array().unwrap().len(), 4);
    let comp = s.active_comp().unwrap().clone();
    let first = comp.layer(effectcraft_project::LayerId(r["nulls"][0].as_u64().unwrap())).unwrap();
    let e = first.props.prop("transform/position").unwrap().expr.as_ref().unwrap().text.clone();
    assert!(e.contains("thisComp.layer(\"Plate\")") && e.contains(".points()[0]"), "{e}");
    // The new nulls are selected now; `layers` names the layer whose path is used.
    let r = s.execute("layer.create", json!({"op": "nullTracing", "layers": [l]})).unwrap();
    let n = r["null"].as_u64().unwrap();
    let comp = s.active_comp().unwrap().clone();
    let e = comp.layer(effectcraft_project::LayerId(n)).unwrap().props.prop("transform/position").unwrap().expr.as_ref().unwrap().text.clone();
    assert!(e.contains("pointOnPath(effect(\"Progress\")(\"Slider\") / 100)"), "{e}");
    let r = s.execute("layer.create", json!({"op": "nullsPathPoints", "layers": [l]})).unwrap();
    assert_eq!(r["nulls"].as_array().unwrap().len(), 4);
    let comp = s.active_comp().unwrap().clone();
    let plate = comp.layer(effectcraft_project::LayerId(l)).unwrap();
    assert!(plate.props.prop("masks/#1/path").unwrap().expr.as_ref().unwrap().text.contains("createPath(pts"));
    // A layer without a path is still an error.
    assert!(s.execute("layer.create", json!({"op": "nullTracing", "layers": [n]})).is_err());
}

#[test]
fn layer_create_null_path_menu_ops_use_the_named_layer_not_the_selected_path() {
    let (mut s, a) = masked();
    let b = s.execute("layer.newSolid", json!({"name": "Other", "color": "#808080", "width": 40, "height": 40})).unwrap()["layer"].as_u64().unwrap();
    s.execute("mask.new", json!({"layer": b, "vertices": [[0, 0], [40, 0], [40, 40]], "closed": true})).unwrap();
    // A path on layer A is selected, but `layers: [B]` names layer B: B's path is used.
    s.execute("prop.select", json!({"layer": a, "path": "masks/#1/path"})).unwrap();
    let r = s.execute("layer.create", json!({"op": "nullsPathPoints", "layers": [b]})).unwrap();
    assert_eq!(r["nulls"].as_array().unwrap().len(), 3);
    let comp = s.active_comp().unwrap().clone();
    assert!(comp.layer(effectcraft_project::LayerId(b)).unwrap().props.prop("masks/#1/path").unwrap().expr.is_some());
    assert!(comp.layer(effectcraft_project::LayerId(a)).unwrap().props.prop("masks/#1/path").unwrap().expr.is_none());
    // An empty `layers` array is refused rather than falling back to the selection.
    s.execute("layer.select", json!({"layers": [a]})).unwrap();
    assert!(s.execute("layer.create", json!({"op": "nullsFollowing", "layers": []})).is_err());
    // `layers` beats `layer`; a `layers` that is not an array is refused.
    s.execute("prop.select", json!({"layer": a, "path": "masks/#1/path"})).unwrap();
    let r = s.execute("layer.create", json!({"op": "nullsFollowing", "layer": a, "layers": [b]})).unwrap();
    assert_eq!(r["nulls"].as_array().unwrap().len(), 3);
    assert!(s.execute("layer.create", json!({"op": "nullsFollowing", "layers": "x"})).is_err());
    assert!(s.execute("layer.create", json!({"op": "nullsFollowing", "layers": [null]})).is_err());
}

#[test]
fn layer_create_null_path_menu_ops_stay_on_the_path_when_a_puppet_pin_is_selected() {
    let (mut s, l) = masked();
    s.execute("layer.select", json!({"layers": [l]})).unwrap();
    s.execute("puppet.addPin", json!({"layer": l, "position": [10, 10]})).unwrap();
    assert!(!crate::cmd::puppet::selected_pins(&s).is_empty());
    let r = s.execute("layer.create", json!({"op": "nullsPathPoints", "layers": [l]})).unwrap();
    assert_eq!(r["nulls"].as_array().unwrap().len(), 4);
    let comp = s.active_comp().unwrap().clone();
    let plate = comp.layer(effectcraft_project::LayerId(l)).unwrap();
    assert!(plate.props.prop("masks/#1/path").unwrap().expr.is_some());
}
