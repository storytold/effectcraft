//! The persistent disk cache (PRV-2) through the session: settings, layer cache persistence
//! across restarts, invalidation on edits, purging.

use serde_json::json;

use crate::Session;
use crate::render::RenderOpts;

fn folder(name: &str) -> String {
    let d = std::env::temp_dir().join(format!("effectcraft-session-disk-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d.to_string_lossy().to_string()
}

fn session(dir: &str) -> Session {
    let mut s = Session::default();
    s.execute_checked("prefs.set", json!({"values": {"disk.diskCacheFolder": dir, "disk.diskCacheEnabled": true}})).unwrap();
    // Write every layer buffer, however quick to render.
    s.disk_cache.as_ref().unwrap().set_min_layer_ms(0);
    s
}

fn project(s: &mut Session) -> effectcraft_project::ItemId {
    s.execute("comp.new", json!({"name": "D", "width": 160, "height": 90, "frameRate": 30, "duration": 1})).unwrap();
    s.execute("layer.newSolid", json!({"color": "#3080ff", "width": 80, "height": 40})).unwrap();
    s.execute("effect.apply", json!({"layer": "#1", "effect": "Gaussian Blur"})).unwrap();
    s.execute("prop.set", json!({"layer": "#1", "path": "effects/#1/blurriness", "value": 12})).unwrap();
    s.active_comp_id().unwrap()
}

#[test]
fn disk_cache_settings_persistence_and_invalidation() {
    crate::tests::roto::hold_roto_cache_test_lock();
    let dir = folder("persist");
    let mut s = session(&dir);
    let st = s.execute_checked("cache.diskStats", json!({})).unwrap();
    assert_eq!(st["enabled"], json!(true));
    assert_eq!(st["maxBytes"], json!(20u64 << 30));
    let cid = project(&mut s);
    let t = s.time();
    let first = s.render(cid, t, RenderOpts::default());
    let dc = s.disk_cache.clone().unwrap();
    dc.flush();
    let written = dc.stats().entries;
    assert!(written > 0, "layer buffers written");
    // "Restart": a new session on the same folder and project renders from disk.
    let saved = s.project.clone();
    drop(s);
    let mut s2 = session(&dir);
    s2.project = saved;
    s2.bump();
    s2.open_comp(cid);
    let dc2 = s2.disk_cache.clone().unwrap();
    assert_eq!(dc2.stats().entries, written);
    let again = s2.render(cid, t, RenderOpts::default());
    assert!(dc2.stats().hits > 0, "{:?}", dc2.stats());
    assert_eq!(again.data, first.data, "disk-cached pixels are exact");
    // An edit changes the keys: a miss, and new entries.
    let hits = dc2.stats().hits;
    s2.execute("prop.set", json!({"layer": "#1", "path": "effects/#1/blurriness", "value": 20})).unwrap();
    let edited = s2.render(cid, t, RenderOpts::default());
    assert_ne!(edited.data, first.data);
    assert_eq!(dc2.stats().hits, hits);
    dc2.flush();
    assert!(dc2.stats().entries > written);
    // Purge ▸ All Disk Cache empties it; memory purge leaves the disk alone.
    let r = s2.execute_checked("edit.purge", json!({"what": "memory"})).unwrap();
    assert_eq!(r["diskEntries"], json!(0));
    assert!(dc2.stats().entries > 0);
    let r = s2.execute_checked("edit.purge", json!({"what": "disk"})).unwrap();
    assert!(r["diskEntries"].as_u64().unwrap() > 0);
    assert_eq!(dc2.stats().entries, 0);
    s2.wait_jobs();
    // Disabling detaches it.
    s2.execute_checked("prefs.set", json!({"key": "disk.diskCacheEnabled", "value": false})).unwrap();
    assert!(s2.disk_cache.is_none());
    assert!(s2.layer_cache.disk().is_none());
}

/// Puts an instance of the plug-in effect `id` on the comp's first layer: a project holds it the
/// same way whether the plug-in is installed or not.
fn add_plugin_instance(s: &mut Session, cid: effectcraft_project::ItemId, id: &str) {
    let p = std::sync::Arc::make_mut(&mut s.project);
    let mut next = p.next_id;
    let mut g = effectcraft_project::build::Ids(&mut next).group(id, "Red");
    g.kind = effectcraft_project::GroupKind::Effect { effect: id.to_string() };
    p.next_id = next;
    p.comp_mut(cid).unwrap().layers[0].props.sub_mut("effects").unwrap().children.push(g.into());
}

/// Registers the plug-in effect `id`, which paints its layer red.
fn install_plugin(id: &str) {
    use effectcraft_effects::plugin::{EffectPlugin, PluginFrame, PluginManifest, PluginParams, register_plugin};
    struct Red(PluginManifest);
    impl EffectPlugin for Red {
        fn manifest(&self) -> &PluginManifest {
            &self.0
        }
        fn render(&self, frame: &mut PluginFrame, _: &PluginParams, _: f64) -> Result<(), String> {
            frame.pixels.fill([1.0, 0.0, 0.0, 1.0]);
            Ok(())
        }
    }
    let m = PluginManifest {
        api: 2,
        id: id.into(),
        name: "Red".into(),
        category: "Test Plug-ins".into(),
        version: "1".into(),
        author: String::new(),
        description: String::new(),
        params: vec![],
    };
    register_plugin(std::sync::Arc::new(Red(m))).unwrap();
}

/// Without its plug-in an effect leaves the layer as it is. The buffer cached like that is not
/// used once the plug-in is installed, although the project and its files are the same.
#[test]
fn a_plugin_effect_installed_between_sessions_draws_over_its_cached_layer() {
    const ID: &str = "org.test.engine.installed-between-sessions";
    let dir = folder("plugin");
    let mut s = session(&dir);
    let cid = project(&mut s);
    add_plugin_instance(&mut s, cid, ID);
    let t = s.time();
    let without = s.render(cid, t, RenderOpts::default());
    let dc = s.disk_cache.clone().unwrap();
    dc.flush();
    assert!(dc.stats().entries > 0, "layer buffers written");
    let saved = s.project.clone();
    drop(s);

    install_plugin(ID);

    let mut s2 = session(&dir);
    s2.project = saved;
    s2.bump();
    s2.open_comp(cid);
    assert_ne!(s2.render(cid, t, RenderOpts::default()).data, without.data);
}

/// The frames the viewers keep on disk were made without the effect too: the comps that draw it,
/// nested or not, get new keys once its plug-in is installed. Other comps keep theirs, and so
/// does a comp whose instance is switched off.
#[test]
fn installing_a_plugin_changes_the_content_keys_of_the_comps_that_draw_its_effect() {
    const ID: &str = "org.test.engine.installed-content-key";
    let mut s = Session::default();
    let plain = project(&mut s);
    let off = project(&mut s);
    add_plugin_instance(&mut s, off, ID);
    s.execute("effect.toggle", json!({"layer": "#1", "effect": ID, "value": false})).unwrap();
    let layer_off = project(&mut s);
    add_plugin_instance(&mut s, layer_off, ID);
    std::sync::Arc::make_mut(&mut s.project).comp_mut(layer_off).unwrap().layers[0].switches.effects = false;
    let inner = project(&mut s);
    add_plugin_instance(&mut s, inner, ID);
    let outer = project(&mut s);
    s.execute("layer.addItem", json!({"item": inner.0})).unwrap();
    let keys = |s: &Session| [plain, off, layer_off, inner, outer].map(|c| effectcraft_render::disk_cache::comp_content_key(&s.project, c));
    let before = keys(&s);

    install_plugin(ID);

    let after = keys(&s);
    assert_eq!(after[..3], before[..3], "comps that don't draw it");
    assert_ne!(after[3], before[3], "the comp with the effect");
    assert_ne!(after[4], before[4], "the comp that nests it");
}

/// A helper started after the project opened (Scan for Effect Helpers) changes the pixels of the
/// comps that use its effects without an edit: the viewers let go of the frames made without
/// them. Without such an effect in the project they keep their frames.
#[test]
fn a_helper_started_later_purges_the_frames_made_without_its_effects() {
    const UNUSED: &str = "org.test.engine.started-later-unused";
    const USED: &str = "org.test.engine.started-later-used";
    let hooks = |scan| crate::HelperHooks { scan, load: |_| Ok(json!({"loaded": [], "errors": []})), list: || json!({"helpers": [], "blocked": []}) };
    let purges = |s: &mut Session| {
        s.drain_events();
        s.execute("effect.helpers.scan", json!({})).unwrap();
        s.drain_events().contains(&crate::Event::PurgeCaches)
    };
    let mut s = Session::default();
    let cid = project(&mut s);
    s.helpers = Some(hooks(|_| {
        install_plugin(UNUSED);
        json!({"paths": [], "helpers": [], "loaded": [UNUSED], "errors": []})
    }));
    assert!(!purges(&mut s), "no effect of the project changed");
    // (Undo marks the instances for an upgrade: the next scan still tells which effects are new)
    s.execute("edit.undo", json!({})).unwrap();
    add_plugin_instance(&mut s, cid, USED);
    s.helpers = Some(hooks(|_| {
        install_plugin(USED);
        json!({"paths": [], "helpers": [], "loaded": [USED], "errors": []})
    }));
    assert!(purges(&mut s), "the frames on screen hide the effect");
    s.helpers = Some(hooks(|_| json!({"paths": [], "helpers": [], "loaded": [], "errors": []})));
    assert!(!purges(&mut s), "a scan that finds nothing new");
}

/// Undo, redo and a jump to another branch of the history bring back states whose frames may still
/// be in memory: an effect that only such a state uses counts as well.
#[test]
fn a_helper_started_later_purges_the_frames_of_states_in_the_history() {
    type Leave = fn(&mut Session, effectcraft_project::ItemId, &str);
    let removed: Leave = |s, cid, id| {
        add_plugin_instance(s, cid, id);
        s.execute("effect.remove", json!({"layer": "#1", "effect": id})).unwrap();
    };
    let undone: Leave = |s, cid, id| {
        s.execute("comp.settings", json!({"name": "With"})).unwrap();
        add_plugin_instance(s, cid, id);
        s.execute("edit.undo", json!({})).unwrap();
    };
    for (id, leave, branch) in
        [("org.test.engine.history-undo", removed, false), ("org.test.engine.history-redo", undone, false), ("org.test.engine.history-branch", undone, true)]
    {
        let mut s = Session::default();
        let cid = project(&mut s);
        leave(&mut s, cid, id);
        if branch {
            s.execute("comp.settings", json!({"name": "Another way"})).unwrap();
            assert_eq!((s.history.redo.len(), s.history.branches.len()), (0, 1), "{id}");
        }
        assert!(!serde_json::to_string(&*s.project).unwrap().contains(id), "{id}: the project as it is doesn't use it");
        s.helpers = Some(crate::HelperHooks {
            scan: |_| json!({"paths": [], "helpers": [], "loaded": [], "errors": []}),
            load: |_| Ok(json!({"loaded": [], "errors": []})),
            list: || json!({"helpers": [], "blocked": []}),
        });
        install_plugin(id);
        s.drain_events();
        s.execute("effect.helpers.scan", json!({})).unwrap();
        assert!(s.drain_events().contains(&crate::Event::PurgeCaches), "{id}");
    }
}

/// A Plug-in Library install registers its effects on a thread, after the command that started it
/// ended: the poll that finishes the job purges the frames made without them.
#[test]
fn an_effect_registered_in_the_background_purges_the_frames_made_without_it() {
    const ID: &str = "org.test.engine.registered-in-the-background";
    let mut s = Session::default();
    let cid = project(&mut s);
    add_plugin_instance(&mut s, cid, ID);
    let purges = |s: &mut Session| {
        s.poll_library();
        s.drain_events().contains(&crate::Event::PurgeCaches)
    };
    s.drain_events();
    assert!(!purges(&mut s), "nothing registered yet");
    std::thread::spawn(|| install_plugin(ID)).join().unwrap();
    assert!(purges(&mut s), "the frames on screen hide the effect");
    assert!(!purges(&mut s), "only once");
}

/// The comp key comes from the project in memory: a footage file that changes on disk doesn't
/// change it (the entries check their own files, #3184); edits that change pixels do.
#[test]
fn comp_content_keys_come_from_memory() {
    let dir = folder("keys");
    let mut s = session(&dir);
    let foot = std::env::temp_dir().join(format!("effectcraft-keys-{}.png", std::process::id()));
    std::fs::write(&foot, b"one").unwrap();
    s.edit("add", None, |p, _| {
        let f = effectcraft_project::Footage {
            path: foot.to_string_lossy().to_string(),
            kind: effectcraft_project::FootageKind::Still,
            width: 1,
            height: 1,
            pixel_aspect: 1.0,
            frame_rate: effectcraft_time::FrameRate::FPS_30,
            native_rate: None,
            duration: effectcraft_time::Tick::ZERO,
            has_video: true,
            has_audio: false,
            alpha: effectcraft_project::AlphaMode::Ignore,
            premul_color: [0.0; 3],
            loop_count: 1,
            codec: "PNG".into(),
            missing: false,
            sequence: vec![],
            color_profile: None,
            layer: None,
            ..Default::default()
        };
        p.add_item("f.png", effectcraft_color::Label::Lavender, None, effectcraft_project::ItemKind::Footage(f));
        Ok(())
    })
    .unwrap();
    let cid = project(&mut s);
    let k1 = effectcraft_render::disk_cache::comp_content_key(&s.project, cid);
    std::fs::write(&foot, b"two, longer").unwrap();
    assert_eq!(effectcraft_render::disk_cache::comp_content_key(&s.project, cid), k1, "no file is looked at");
    s.execute("prop.set", json!({"layer": "#1", "path": "transform/opacity", "value": 50})).unwrap();
    let k2 = effectcraft_render::disk_cache::comp_content_key(&s.project, cid);
    assert_ne!(k1, k2);
    // Switches that don't change pixels (Audio, Lock, Shy, Hide Shy Layers) don't change it (#103).
    for sw in ["audio", "lock", "shy"] {
        s.execute("layer.setSwitch", json!({"layers": ["#1"], "switch": sw, "value": sw != "audio"})).unwrap();
    }
    s.execute("comp.setSwitch", json!({"switch": "hideShy", "value": true})).unwrap();
    assert_eq!(effectcraft_render::disk_cache::comp_content_key(&s.project, cid), k2);
    // Unrelated comps do not change it.
    s.execute("comp.new", json!({"name": "Other", "width": 10, "height": 10, "frameRate": 30, "duration": 1})).unwrap();
    assert_eq!(effectcraft_render::disk_cache::comp_content_key(&s.project, cid), k2);
    // A proxy, and its Use Proxy switch, change the pixels.
    let set_proxy = |s: &mut Session, enabled: bool| {
        let it = std::sync::Arc::make_mut(&mut s.project).items.get_mut(&cid).unwrap();
        it.proxy = Some(Box::new(effectcraft_project::Proxy { footage: effectcraft_project::Footage::default(), enabled }));
        effectcraft_render::disk_cache::comp_content_key(&s.project, cid)
    };
    let k3 = set_proxy(&mut s, true);
    assert_ne!(k3, k2);
    assert_ne!(set_proxy(&mut s, false), k3);
}

/// No salt and no scan (#3184, replacing the background footage salt of #3106): the disk cache
/// is attached to the layer cache as soon as it is switched on, and stays attached through
/// edits that add footage (a large image sequence included), settings changes and opening a
/// project, none of which looks at a single file for it. The first render may use it at once.
#[test]
fn the_disk_cache_is_attached_at_once_and_edits_do_no_file_work() {
    let dir = folder("attach");
    let mut s = session(&dir);
    let dc = s.disk_cache.clone().unwrap();
    let attached = |s: &Session| s.layer_cache.disk().is_some_and(|d| std::sync::Arc::ptr_eq(&d, &dc));
    assert!(attached(&s), "attached at once");
    // A sequence of 5000 frames that don't even exist.
    let seq_dir = std::env::temp_dir().join(format!("effectcraft-no-scan-{}", std::process::id()));
    let f = effectcraft_project::Footage {
        path: seq_dir.join("f_00000.exr").to_string_lossy().to_string(),
        kind: effectcraft_project::FootageKind::Sequence,
        sequence: (0..5000).map(|i| seq_dir.join(format!("f_{i:05}.exr")).to_string_lossy().to_string()).collect(),
        width: 8,
        height: 8,
        has_video: true,
        ..Default::default()
    };
    s.edit("add", None, |p, _| {
        p.add_item("seq", effectcraft_color::Label::None, None, effectcraft_project::ItemKind::Footage(f));
        Ok(())
    })
    .unwrap();
    assert!(attached(&s), "an import keeps it attached");
    let cid = project(&mut s);
    s.execute("prop.set", json!({"layer": "#1", "path": "transform/opacity", "value": 50})).unwrap();
    s.execute_checked("prefs.set", json!({"key": "disk.diskCacheMaxGb", "value": 30})).unwrap();
    assert!(attached(&s), "edits and other settings keep it attached");
    let same = (*s.project).clone();
    s.replace_project(same, None);
    assert!(attached(&s), "opening a project keeps it attached");
    // The first render uses it: a solid reads no file, so nothing is checked either.
    s.render(cid, s.time(), RenderOpts::default());
    dc.flush();
    assert!(dc.stats().entries > 0, "written by the first render");
    assert_eq!(dc.file_checks(), 0, "no file looked at for the disk cache");
    // Switched off and on: attached again at once.
    s.execute_checked("prefs.set", json!({"key": "disk.diskCacheEnabled", "value": false})).unwrap();
    assert!(s.layer_cache.disk().is_none());
    s.execute_checked("prefs.set", json!({"key": "disk.diskCacheEnabled", "value": true})).unwrap();
    assert!(s.layer_cache.disk().is_some());
}

/// Marker edits keep the disk key (the sound of a playing preview must not wait for frames to
/// render again, #1083); an expression that reads markers makes them count.
#[test]
fn markers_keep_the_content_key_unless_an_expression_reads_them() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "M", "width": 8, "height": 8, "frameRate": 30, "duration": 2})).unwrap();
    let cid = s.active_comp_id().unwrap();
    let l = s.execute("layer.newSolid", json!({"color": "#ff0000"})).unwrap()["layer"].as_u64().unwrap();
    let key = |s: &Session| effectcraft_render::disk_cache::comp_content_key(&s.project, cid);
    let k0 = key(&s);
    s.execute("comp.addMarker", json!({"time": 0.5, "comment": "beat"})).unwrap();
    s.execute("markers.set", json!({"layer": l, "new": true, "time": 0.25})).unwrap();
    assert_eq!(key(&s), k0, "markers");
    s.execute("prop.setExpression", json!({"layer": l, "path": "transform/opacity", "expression": "thisComp.marker.numKeys"})).unwrap();
    let k1 = key(&s);
    assert_ne!(k1, k0);
    s.execute("comp.addMarker", json!({"time": 1.0})).unwrap();
    assert_ne!(key(&s), k1, "a marker read by an expression");
}

/// A protected marker with a duration retimes a stretched precomp layer (Responsive Design), so
/// changing it changes the key of the comp that nests it; a plain marker beside it does not.
#[test]
fn protected_markers_with_a_duration_change_the_content_key() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Inner", "width": 8, "height": 8, "frameRate": 30, "duration": 4})).unwrap();
    let inner = s.active_comp_id().unwrap();
    s.execute("layer.newSolid", json!({"color": "#ff0000"})).unwrap();
    s.execute("comp.new", json!({"name": "Outer", "width": 8, "height": 8, "frameRate": 30, "duration": 10})).unwrap();
    let outer = s.active_comp_id().unwrap();
    let l = s.execute("layer.addItem", json!({"item": inner.0})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.select", json!({"layers": [l]})).unwrap();
    s.execute("layer.timeStretch", json!({"percent": 200})).unwrap();
    let key = |s: &Session| effectcraft_render::disk_cache::comp_content_key(&s.project, outer);
    let k0 = key(&s);
    s.execute("comp.addMarker", json!({"comp": inner.0, "time": 2.0, "comment": "beat"})).unwrap();
    assert_eq!(key(&s), k0, "a plain marker");
    s.execute("comp.addMarker", json!({"comp": inner.0, "time": 1.0})).unwrap();
    let index = s.project.comp(inner).unwrap().markers.iter().position(|m| m.time.seconds() == 1.0).unwrap();
    s.execute("markers.set", json!({"comp": inner.0, "index": index, "duration": 1.0, "protected": true})).unwrap();
    let k1 = key(&s);
    assert_ne!(k1, k0, "a protected marker with a duration");
    s.execute("markers.set", json!({"comp": inner.0, "index": index, "duration": 2.0})).unwrap();
    assert_ne!(key(&s), k1, "its duration");
}

/// With expressions the comp key covers what they can read, not the whole project (#3184,
/// #1492): an expression reading only its own comp keeps the key through edits of another comp
/// and of unused footage; `comp("Other")` makes "Other" count (and which comps have that name),
/// not a third comp; a computed name counts every item.
#[test]
fn expressions_reach_only_what_they_name() {
    let mut s = Session::default();
    let comp = |s: &mut Session, name: &str| {
        let c = s.execute("comp.new", json!({"name": name, "width": 8, "height": 8, "frameRate": 30, "duration": 1})).unwrap()["comp"].as_u64().unwrap();
        let l = s.execute("layer.newSolid", json!({"comp": c, "color": "#ff0000"})).unwrap()["layer"].as_u64().unwrap();
        (effectcraft_project::ItemId(c), (c, l))
    };
    let (main, ml) = comp(&mut s, "Main");
    let (_, ol) = comp(&mut s, "Other");
    let (third, tl) = comp(&mut s, "Third");
    let unused = s.edit("add", None, |p, _| {
        let f = effectcraft_project::Footage { path: "/nowhere/a.png".into(), has_video: true, ..Default::default() };
        Ok(p.add_item("a.png", effectcraft_color::Label::None, None, effectcraft_project::ItemKind::Footage(f)))
    });
    let unused = unused.unwrap();
    let key = |s: &Session| effectcraft_render::disk_cache::comp_content_key(&s.project, main);
    let expr = |s: &mut Session, (comp, layer): (u64, u64), text: &str| {
        s.execute("prop.setExpression", json!({"comp": comp, "layer": layer, "path": "transform/opacity", "expression": text})).unwrap();
    };
    let opacity = |s: &mut Session, (comp, layer): (u64, u64), v: f64| {
        s.execute("prop.set", json!({"comp": comp, "layer": layer, "path": "transform/opacity", "value": v})).unwrap();
    };
    let repath = |s: &mut Session, path: &str| {
        let path = path.to_string();
        s.edit("repath", None, move |p, _| {
            if let Some(effectcraft_project::ItemKind::Footage(f)) = p.item_mut(unused).map(|i| &mut i.kind) {
                f.path = path;
            }
            Ok(())
        })
        .unwrap();
    };
    // Its own comp only.
    expr(&mut s, ml, "thisComp.layer(1).transform.rotation + wiggle(1, 1)[0]");
    expr(&mut s, ol, "wiggle(2, 10)");
    let k0 = key(&s);
    opacity(&mut s, ol, 40.0);
    expr(&mut s, tl, "time * 10");
    repath(&mut s, "/nowhere/b.png");
    s.execute("comp.addMarker", json!({"comp": third.0, "time": 0.5})).unwrap();
    assert_eq!(key(&s), k0, "edits elsewhere keep the key");
    // An edit in the comp itself changes it.
    opacity(&mut s, ml, 30.0);
    assert_ne!(key(&s), k0);
    // `comp("Other")`: Other counts, Third doesn't.
    expr(&mut s, ml, "comp(\"Other\").layer(1).transform.opacity");
    let k1 = key(&s);
    expr(&mut s, ol, "wiggle(3, 10)");
    let k2 = key(&s);
    assert_ne!(k2, k1, "the comp it names");
    opacity(&mut s, tl, 20.0);
    repath(&mut s, "/nowhere/c.png");
    assert_eq!(key(&s), k2, "a comp it doesn't name");
    // Another comp taking the name changes what it may read.
    s.edit("rename", None, |p, _| {
        p.item_mut(third).unwrap().name = "Other".into();
        Ok(())
    })
    .unwrap();
    let k3 = key(&s);
    assert_ne!(k3, k2, "a second comp named Other");
    // A computed name reaches every item.
    expr(&mut s, ml, "comp(\"Oth\" + \"er\").layer(1).transform.opacity");
    let k4 = key(&s);
    repath(&mut s, "/nowhere/d.png");
    assert_ne!(key(&s), k4, "unused footage counts with a computed name");
}

/// Markers count only for the comps whose expressions can read them (#1083): an expression in
/// another comp that reads markers leaves this comp's markers out of its key.
#[test]
fn markers_count_only_where_an_expression_can_read_them() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "M", "width": 8, "height": 8, "frameRate": 30, "duration": 2})).unwrap();
    let cid = s.active_comp_id().unwrap();
    s.execute("layer.newSolid", json!({"color": "#ff0000"})).unwrap();
    let other = s.execute("comp.new", json!({"name": "N", "width": 8, "height": 8, "frameRate": 30, "duration": 2})).unwrap()["comp"].as_u64().unwrap();
    let ol = s.execute("layer.newSolid", json!({"comp": other, "color": "#ff0000"})).unwrap()["layer"].as_u64().unwrap();
    s.execute("prop.setExpression", json!({"comp": other, "layer": ol, "path": "transform/opacity", "expression": "thisComp.marker.numKeys"})).unwrap();
    let key = |s: &Session| effectcraft_render::disk_cache::comp_content_key(&s.project, cid);
    let k0 = key(&s);
    s.execute("comp.addMarker", json!({"comp": cid.0, "time": 0.5, "comment": "beat"})).unwrap();
    assert_eq!(key(&s), k0, "no expression of M reads its markers");
    s.execute("prop.setExpression", json!({"comp": other, "layer": ol, "path": "transform/opacity", "expression": "comp(\"M\").marker.numKeys"})).unwrap();
    let other_key = |s: &Session| effectcraft_render::disk_cache::comp_content_key(&s.project, effectcraft_project::ItemId(other));
    let n0 = other_key(&s);
    s.execute("comp.addMarker", json!({"comp": cid.0, "time": 1.0})).unwrap();
    assert_ne!(other_key(&s), n0, "N reads M's markers");
    assert_eq!(key(&s), k0, "M itself still doesn't");
}

/// File ▸ Reload Footage drops the disk entries made of the item's files (#3184): a file
/// replaced by one with the same size and modification time is read again (the check on hit
/// can't tell), and entries of other files stay.
#[test]
fn reload_footage_drops_the_entries_of_its_files() {
    use crate::render::reads::{FileStamp, ReadFile, ReadFiles};
    struct Probe;
    impl crate::Importer for Probe {
        fn probe(&self, path: &str) -> std::result::Result<effectcraft_project::Footage, String> {
            Ok(effectcraft_project::Footage {
                path: path.into(),
                kind: effectcraft_project::FootageKind::Still,
                width: 1,
                height: 1,
                has_video: true,
                ..Default::default()
            })
        }
    }
    let dir = folder("reload");
    let mut s = Session { importer: Some(std::sync::Arc::new(Probe)), ..Default::default() };
    s.execute_checked("prefs.set", json!({"values": {"disk.diskCacheFolder": &dir, "disk.diskCacheEnabled": true}})).unwrap();
    let src = std::path::Path::new(&dir).join("src");
    std::fs::create_dir_all(&src).unwrap();
    let mut add = |name: &str| {
        let p = src.join(name);
        std::fs::write(&p, b"aa").unwrap();
        let path = p.to_string_lossy().to_string();
        let f = effectcraft_project::Footage {
            path: path.clone(),
            kind: effectcraft_project::FootageKind::Still,
            width: 1,
            height: 1,
            has_video: true,
            ..Default::default()
        };
        let id = s.edit("add", None, |p, _| Ok(p.add_item(name, effectcraft_color::Label::None, None, effectcraft_project::ItemKind::Footage(f)))).unwrap();
        (id, path)
    };
    let (a, a_path) = add("a.png");
    let (_, b_path) = add("b.png");
    let dc = s.disk_cache.clone().unwrap();
    let read = |p: &str| -> ReadFiles { [ReadFile::new(p, FileStamp::native(p).unwrap())].into_iter().collect() };
    dc.put_frame_now(1, 1, 1, &[1; 4], &read(&a_path));
    dc.put_frame_now(2, 1, 1, &[2; 4], &read(&b_path));
    dc.put_layer_now(3, &effectcraft_effects::Buf { img: effectcraft_raster::Image::new(1, 1), offset: [0.0; 2], scale: 1.0 }, &read(&a_path));
    // Other bytes, same size, the old time back.
    let t = std::fs::metadata(&a_path).unwrap().modified().unwrap();
    std::fs::write(&a_path, b"AA").unwrap();
    std::fs::File::options().append(true).open(&a_path).unwrap().set_modified(t).unwrap();
    assert!(dc.contains(crate::render::disk_cache::Kind::Frame, 1));
    s.execute_checked("file.reloadFootage", json!({"item": a.0})).unwrap();
    dc.flush();
    assert!(dc.get_frame(1, None).is_none(), "the reloaded file's frame renders again");
    assert!(dc.get_layer(3, None).is_none(), "and its layer buffer");
    assert!(dc.get_frame(2, None).is_some(), "another file's frame stays");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Reload Footage while the disk cache is off (#3184): when it is switched on later in the
/// session, the entries made of the reloaded files are dropped before anything is read from it
/// (a file replaced by one with the same size and time would pass the check on hit); entries of
/// other files stay.
#[test]
fn reload_footage_while_the_disk_cache_is_off_drops_its_entries_when_it_is_on() {
    use crate::render::disk_cache::{DiskCache, Kind};
    use crate::render::reads::{FileStamp, ReadFile, ReadFiles};
    struct Probe;
    impl crate::Importer for Probe {
        fn probe(&self, path: &str) -> std::result::Result<effectcraft_project::Footage, String> {
            Ok(effectcraft_project::Footage {
                path: path.into(),
                kind: effectcraft_project::FootageKind::Still,
                width: 1,
                height: 1,
                has_video: true,
                ..Default::default()
            })
        }
    }
    let dir = folder("reload-off");
    let src = std::path::Path::new(&dir).join("src");
    std::fs::create_dir_all(&src).unwrap();
    let mut s = Session { importer: Some(std::sync::Arc::new(Probe)), ..Default::default() };
    let mut add = |name: &str| {
        let p = src.join(name);
        std::fs::write(&p, b"aa").unwrap();
        let path = p.to_string_lossy().to_string();
        let f = effectcraft_project::Footage {
            path: path.clone(),
            kind: effectcraft_project::FootageKind::Still,
            width: 1,
            height: 1,
            has_video: true,
            ..Default::default()
        };
        let id = s.edit("add", None, |p, _| Ok(p.add_item(name, effectcraft_color::Label::None, None, effectcraft_project::ItemKind::Footage(f)))).unwrap();
        (id, path)
    };
    let (a, a_path) = add("a.png");
    let (_, b_path) = add("b.png");
    // Entries from an earlier session in the cache folder.
    let read = |p: &str| -> ReadFiles { [ReadFile::new(p, FileStamp::native(p).unwrap())].into_iter().collect() };
    {
        let dc = DiskCache::open(&dir, 1 << 30).unwrap();
        dc.put_frame_now(1, 1, 1, &[1; 4], &read(&a_path));
        dc.put_frame_now(2, 1, 1, &[2; 4], &read(&b_path));
        dc.put_layer_now(3, &effectcraft_effects::Buf { img: effectcraft_raster::Image::new(1, 1), offset: [0.0; 2], scale: 1.0 }, &read(&a_path));
    }
    // Other bytes, same size, the old time back; reloaded while the cache is off.
    let t = std::fs::metadata(&a_path).unwrap().modified().unwrap();
    std::fs::write(&a_path, b"AA").unwrap();
    std::fs::File::options().append(true).open(&a_path).unwrap().set_modified(t).unwrap();
    assert!(s.disk_cache.is_none());
    s.execute_checked("file.reloadFootage", json!({"item": a.0})).unwrap();
    // Switched on: the reloaded file's entries are misses from the start, and then gone.
    s.execute_checked("prefs.set", json!({"values": {"disk.diskCacheFolder": &dir, "disk.diskCacheEnabled": true}})).unwrap();
    let dc = s.disk_cache.clone().unwrap();
    assert!(dc.get_frame(1, None).is_none(), "the reloaded file's frame renders again");
    assert!(dc.get_layer(3, None).is_none(), "and its layer buffer");
    dc.flush();
    assert!(!dc.contains(Kind::Frame, 1) && !dc.contains(Kind::Layer, 3));
    assert!(dc.get_frame(2, None).is_some(), "another file's frame stays");
    assert!(s.pending_disk_drops.is_empty(), "applied once");
    drop(dc);
    drop(s);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The `.ecc` entry files anywhere under the cache folder `dir`.
fn entry_files(dir: &str) -> usize {
    fn walk(p: &std::path::Path) -> usize {
        match std::fs::read_dir(p) {
            Ok(entries) => entries.flatten().map(|e| walk(&e.path())).sum(),
            Err(_) => usize::from(p.extension().is_some_and(|x| x == "ecc")),
        }
    }
    walk(std::path::Path::new(dir))
}

/// #4895: Purge ▸ All Disk Cache empties the index at once and deletes the files in a
/// background job (Window ▸ Progress), so the interface does not wait for them; `wait: true`
/// deletes them before it returns.
#[test]
fn purging_the_disk_cache_deletes_its_files_in_the_background() {
    crate::tests::roto::hold_roto_cache_test_lock();
    for wait in [false, true] {
        let dir = folder(&format!("purge-job-{wait}"));
        let mut s = session(&dir);
        let cid = project(&mut s);
        let t = s.time();
        let dc = s.disk_cache.clone().unwrap();
        s.render(cid, t, RenderOpts::default());
        dc.flush();
        let entries = dc.stats().entries;
        assert!(entries > 0 && entry_files(&dir) == entries, "wait {wait}: {entries} entries written");
        let params = if wait { json!({"what": "disk", "wait": true}) } else { json!({"what": "disk"}) };
        s.drain_events();
        let r = s.execute_checked("edit.purge", params).unwrap();
        assert_eq!(r["diskEntries"], json!(entries), "wait {wait}");
        assert_eq!(dc.stats().entries, 0, "wait {wait}: the index is empty at once");
        assert_eq!(r.get("job").is_some(), !wait, "wait {wait}: {r}");
        if wait {
            assert_eq!(r["left"], json!(0), "wait {wait}: no file is left");
        } else {
            s.wait_jobs();
            let log = s.job_log.last().unwrap();
            assert_eq!((log.kind.as_str(), log.status.as_str(), &log.result["left"]), ("diskPurge", "done", &json!(0)));
        }
        assert_eq!(entry_files(&dir), 0, "wait {wait}: the files are deleted");
        assert_eq!(toasts(&mut s), [("Emptied the disk cache".to_string(), false)], "wait {wait}: one toast, the job's own");
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_combined_purge_reports_memory_before_disk_completion() {
    crate::tests::roto::hold_roto_cache_test_lock();
    for what in ["all", "memoryAndDisk"] {
        let dir = folder(&format!("purge-combined-{what}"));
        let mut s = session(&dir);
        s.disk_cache.as_ref().unwrap().put_frame_now(7, 1, 1, &[1; 4], &effectcraft_render::reads::ReadFiles::default());
        s.drain_events();
        let r = s.execute_checked("edit.purge", json!({"what": what})).unwrap();
        assert!(r["job"].is_string());
        let started = toasts(&mut s);
        assert!(matches!(&started[..], [(msg, false)] if msg.contains("memory") && !msg.contains("disk")), "{what}: {started:?}");
        s.wait_jobs();
        let finished = toasts(&mut s);
        assert!(matches!(&finished[..], [(msg, false)] if msg.contains("memory") && msg.contains("disk")), "{what}: {finished:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn switching_projects_preserves_the_disk_purge_and_only_its_result() {
    let dir = folder("purge-switch");
    let mut s = session(&dir);
    let dc = s.disk_cache.clone().unwrap();
    dc.put_frame_now(7, 1, 1, &[1; 4], &effectcraft_render::reads::ReadFiles::default());
    assert_eq!(entry_files(&dir), 1);
    s.spawn_task("diskPurge", "Project edit", false, |_| Ok(Box::new(|_| panic!("a project job ran on a different project")))).unwrap();
    let r = s.execute_checked("edit.purge", json!({"what": "disk"})).unwrap();
    let id = r["job"].as_str().unwrap();
    s.replace_project(Default::default(), None);
    assert_eq!(s.tasks.len(), 1);
    assert_eq!(s.jobs()[0].id, id);
    s.wait_jobs();
    assert_eq!(s.job_log.len(), 1);
    let log = &s.job_log[0];
    assert_eq!((log.id.as_str(), log.status.as_str(), &log.result["left"]), (id, "done", &json!(0)));
    assert_eq!(entry_files(&dir), 0);
    assert_eq!(toasts(&mut s), [("Emptied the disk cache".to_string(), false)]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn project_switch_does_not_join_a_running_cache_cleanup_or_disable_cancel() {
    let mut s = Session::default();
    let (release, ready) = std::sync::mpsc::channel();
    let r = s
        .spawn_cache_task("diskPurge", "Cache cleanup", false, move |ctl| {
            ready.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
            assert!(ctl.cancelled());
            Err(crate::render_queue::CANCELLED.to_string())
        })
        .unwrap();
    let id = r["job"].as_str().unwrap();
    s.replace_project(Default::default(), None);
    assert!(s.cancel_job(id));
    release.send(()).unwrap();
    s.wait_jobs();
    assert_eq!(s.job_log.last().unwrap().status, "cancelled");
}

fn toasts(s: &mut Session) -> Vec<(String, bool)> {
    s.drain_events().into_iter().filter_map(|e| if let crate::Event::Toast { message, error } = e { Some((message, error)) } else { None }).collect()
}

/// A purge that leaves files says so in one toast, an error, and not also that it purged; the
/// result keeps `left`.
#[cfg(unix)]
#[test]
fn a_purge_that_leaves_files_shows_one_toast_saying_so() {
    use std::os::unix::fs::PermissionsExt;
    crate::tests::roto::hold_roto_cache_test_lock();
    for wait in [false, true] {
        let dir = folder(&format!("purge-left-{wait}"));
        let mut s = session(&dir);
        let cid = project(&mut s);
        let t = s.time();
        s.render(cid, t, RenderOpts::default());
        s.disk_cache.clone().unwrap().flush();
        let version = std::path::Path::new(&dir).join("v1");
        let shards = std::fs::read_dir(&version).unwrap().flatten().filter_map(|kind| std::fs::read_dir(kind.path()).ok()).flatten().flatten();
        let shard = shards.map(|e| e.path()).find(|p| p.is_dir()).unwrap_or_else(|| panic!("no entry shard in {}", version.display()));
        let handle = std::fs::File::open(&shard).unwrap();
        let permissions = handle.metadata().unwrap().permissions();
        handle.set_permissions(std::fs::Permissions::from_mode(0o555)).unwrap();
        if std::fs::write(shard.join("probe"), b"").is_ok() {
            handle.set_permissions(permissions).unwrap();
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }
        s.drain_events();
        let r = s.execute_checked("edit.purge", json!({"what": "disk", "wait": wait}));
        s.wait_jobs();
        handle.set_permissions(permissions).unwrap();
        let toasts = toasts(&mut s);
        if wait {
            let err = r.unwrap_err();
            assert!(err.to_string().contains("could not be deleted"), "{err}");
        } else {
            assert_eq!(r.unwrap()["job"], s.job_log.last().unwrap().id);
        }
        let job = s.job_log.last().unwrap();
        assert_eq!(job.status, "failed");
        assert!(job.result["left"].as_u64().is_some_and(|n| n > 0), "{job:?}");
        assert_eq!(toasts.len(), 1, "{toasts:?}");
        assert!(toasts[0].1 && toasts[0].0.contains("could not be deleted"), "{toasts:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
