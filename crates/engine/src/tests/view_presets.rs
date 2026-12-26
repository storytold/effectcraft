//! 3D view presets (`view.savePreset` and friends).

use effectcraft_geom::{Vec3, vec3};
use effectcraft_render::three_d::camera::{ViewCam, Views3D};
use effectcraft_render::three_d::{CameraState, View3D};
use serde_json::json;

use crate::Session;

/// A `w`x`h` comp with a 3D layer (a comp without one shows no 3D view).
fn session(w: u32, h: u32) -> Session {
    let mut s = Session::default();
    new_comp(&mut s, w, h);
    s
}

/// Open a new `w`x`h` comp with a 3D layer.
fn new_comp(s: &mut Session, w: u32, h: u32) {
    s.execute("comp.new", json!({"name": "C", "width": w, "height": h, "duration": 2})).unwrap();
    let l = s.execute("layer.newSolid", json!({"width": 100, "height": 100})).unwrap()["layer"].clone();
    s.execute("layer.setSwitch", json!({"layers": [l], "switch": "threeD", "value": true})).unwrap();
}

fn vs(s: &Session) -> Views3D {
    s.state.views3d.get(&s.active_comp_id().unwrap()).cloned().unwrap_or_default()
}

fn current(s: &Session) -> View3D {
    vs(s).current
}

/// The camera the current view shows, in the active comp.
fn shown(s: &Session) -> CameraState {
    s.view_camera(s.active_comp_id().unwrap()).unwrap()
}

fn near(a: [f64; 3], b: [f64; 3], tol: f64) -> bool {
    (Vec3::from(a) - Vec3::from(b)).length() < tol
}

fn same_cam(a: &ViewCam, b: &ViewCam) -> bool {
    near(a.eye, b.eye, 1e-6) && near(a.poi, b.poi, 1e-6) && near(a.down, b.down, 1e-9) && (a.zoom - b.zoom).abs() < 1e-6 && a.ortho == b.ortho
}

fn save(s: &mut Session, name: &str) -> u32 {
    s.execute("view.savePreset", json!({"name": name})).unwrap()["id"].as_u64().unwrap() as u32
}

/// Save, pick, update, rename and delete a preset through the commands.
#[test]
fn save_apply_update_rename_delete_a_preset() {
    let mut s = session(1920, 1080);
    s.execute("view.3d.default", json!({})).unwrap();
    s.execute("camera.orbit", json!({"yaw": 30.0})).unwrap();
    let orbited = vs(&s).cam(View3D::Default, 1920.0, 1080.0);
    let id = save(&mut s, " Hero ");
    assert!(s.execute("view.savePreset", json!({"name": "Hero"})).is_err(), "the name is taken");
    assert!(s.execute("view.savePreset", json!({"name": "  "})).is_err());
    let list = s.execute("view.presets", json!({})).unwrap();
    assert_eq!(list[0]["name"], "Hero", "saved trimmed");
    // Picked, the preset shows what the view showed when it was saved.
    s.execute("view.applyPreset", json!({"id": id})).unwrap();
    assert_eq!(current(&s), View3D::Preset(id));
    assert!(same_cam(&vs(&s).cam(View3D::Preset(id), 1920.0, 1080.0), &orbited));
    assert!(!vs(&s).is_changed(View3D::Preset(id)));
    assert_eq!(s.execute("view.get3D", json!({})).unwrap()["label"], "Hero");
    // Moving the preset's view changes the view, not the preset; picking it again goes back.
    s.execute("camera.orbit", json!({"yaw": 10.0})).unwrap();
    assert_eq!(current(&s), View3D::Preset(id), "a preset stays the preset when it is moved");
    assert!(vs(&s).is_changed(View3D::Preset(id)));
    assert_eq!(s.execute("view.get3D", json!({})).unwrap()["changed"], json!(true));
    s.execute("view.applyPreset", json!({"id": id})).unwrap();
    assert!(!vs(&s).is_changed(View3D::Preset(id)));
    assert!(same_cam(&vs(&s).cam(View3D::Preset(id), 1920.0, 1080.0), &orbited));
    // Reset 3D View also goes back to the saved angle.
    s.execute("camera.orbit", json!({"yaw": 10.0})).unwrap();
    s.execute("view.reset3DView", json!({})).unwrap();
    assert!(!vs(&s).is_changed(View3D::Preset(id)));
    // Update: the moved angle becomes the preset.
    s.execute("camera.orbit", json!({"yaw": 10.0})).unwrap();
    let moved = vs(&s).cam(View3D::Preset(id), 1920.0, 1080.0);
    s.execute("view.updatePreset", json!({})).unwrap();
    assert!(!vs(&s).is_changed(View3D::Preset(id)));
    s.execute("view.applyPreset", json!({"id": id})).unwrap();
    assert!(same_cam(&vs(&s).cam(View3D::Preset(id), 1920.0, 1080.0), &moved), "picking it shows the updated angle");
    s.execute("view.3d.front", json!({})).unwrap();
    assert!(s.execute("view.updatePreset", json!({})).is_err(), "Front is not a preset");
    // Rename; a name another preset has is refused.
    let other = save(&mut s, "Other");
    s.execute("view.renamePreset", json!({"id": id, "name": "Hero 2"})).unwrap();
    assert!(s.execute("view.renamePreset", json!({"id": other, "name": "Hero 2"})).is_err());
    assert!(s.execute("view.renamePreset", json!({"id": other, "name": " "})).is_err());
    let names: Vec<String> =
        s.execute("view.presets", json!({})).unwrap().as_array().unwrap().iter().map(|p| p["name"].as_str().unwrap().to_string()).collect();
    assert_eq!(names, ["Hero 2", "Other"]);
    // Replacing keeps the id; a deleted preset is gone.
    assert_eq!(s.execute("view.savePreset", json!({"name": "Other", "replace": true})).unwrap()["id"], json!(other));
    s.execute("view.deletePreset", json!({"id": id})).unwrap();
    assert!(s.execute("view.deletePreset", json!({"id": id})).is_err(), "already gone");
}

/// A deleted preset's id is never given to another preset, since a view may still name it
/// (`preset<id>`); not after the settings are read again either. A settings file from before the
/// id counter starts after the highest id it holds.
#[test]
fn a_deleted_presets_id_is_never_given_again() {
    use crate::config::{ConfigStore, MemoryConfig};
    use crate::prefs::PREFS_FILE;
    let store = std::sync::Arc::new(MemoryConfig::default());
    let session = || {
        let mut s = Session { config: Some(store.clone()), ..Default::default() };
        s.load_settings();
        s.execute("comp.new", json!({"name": "C", "width": 640, "height": 360, "duration": 2})).unwrap();
        s
    };
    let mut s = session();
    let a = save(&mut s, "A");
    let b = save(&mut s, "B");
    s.execute("view.deletePreset", json!({"id": b})).unwrap();
    let c = save(&mut s, "C");
    assert!(c != a && c != b, "the deleted highest id {b} is not given again: {c}");
    s.execute("view.deletePreset", json!({"id": c})).unwrap();
    let mut s = session();
    let d = save(&mut s, "D");
    assert!(![a, b, c].contains(&d), "read back from the file: {d} is new");
    // The same file without the counter (an older one).
    let mut v: serde_json::Value = serde_json::from_str(&store.read(PREFS_FILE).unwrap()).unwrap();
    v.as_object_mut().unwrap().remove("viewPresetNextId");
    store.write(PREFS_FILE, &v.to_string()).unwrap();
    let mut s = session();
    let e = save(&mut s, "E");
    assert!(![a, d].contains(&e), "after the ids in the file: {e}");
}

/// A view whose camera cannot be kept is not saved, and saving it over a preset leaves that
/// preset as it was.
#[test]
fn a_view_that_cannot_be_saved_leaves_the_presets_as_they_were() {
    let mut s = session(640, 360);
    s.execute("view.3d.default", json!({})).unwrap();
    save(&mut s, "Hero");
    let before = s.prefs.view_presets.clone();
    s.execute("view.3d.custom1", json!({})).unwrap();
    // The eye on the point of interest: no direction.
    s.execute("view.set3DViewCamera", json!({"view": "custom1", "eye": [320.0, 180.0, 0.0], "poi": [320.0, 180.0, 0.0]})).unwrap();
    assert!(s.execute("view.savePreset", json!({"name": "Hero", "replace": true})).is_err());
    assert_eq!(s.prefs.view_presets, before, "Hero is kept as it was");
    // Looking straight along its screen-down (the world's down, for this view): no roll.
    s.execute("view.set3DViewCamera", json!({"view": "custom1", "eye": [320.0, -320.0, 0.0], "poi": [320.0, 180.0, 0.0]})).unwrap();
    assert!(s.execute("view.savePreset", json!({"name": "Overhead"})).is_err());
    assert_eq!(s.prefs.view_presets, before);
}

/// Saving never changes which view is shown: the Active Camera view keeps following the camera,
/// and a built-in or custom view stays itself. Saved over the preset it shows, the view shows the
/// preset's new angle, no longer moved.
#[test]
fn saving_keeps_the_view_shown() {
    let mut s = session(640, 360);
    s.execute("layer.newCamera", json!({"position": [100.0, 50.0, -600.0], "poi": [320.0, 180.0, 0.0]})).unwrap();
    assert_eq!(current(&s), View3D::ActiveCamera);
    save(&mut s, "Cam");
    assert_eq!(current(&s), View3D::ActiveCamera, "the Active Camera view keeps following the camera");
    for (cmd, v) in [("view.3d.top", View3D::Top), ("view.3d.custom2", View3D::Custom2), ("view.3d.default", View3D::Default)] {
        s.execute(cmd, json!({})).unwrap();
        save(&mut s, cmd);
        assert_eq!(current(&s), v);
    }
    let hero = save(&mut s, "Hero");
    s.execute("view.applyPreset", json!({"id": hero})).unwrap();
    s.execute("camera.orbit", json!({"yaw": 10.0})).unwrap();
    let moved = vs(&s).cam(View3D::Preset(hero), 640.0, 360.0);
    s.execute("view.savePreset", json!({"name": "Hero", "replace": true})).unwrap();
    assert_eq!(current(&s), View3D::Preset(hero));
    assert!(!vs(&s).is_changed(View3D::Preset(hero)), "saved over itself, it is no longer moved");
    assert!(same_cam(&vs(&s).cam(View3D::Preset(hero), 640.0, 360.0), &moved), "and shows the angle saved");
}

/// What the Active Camera view shows is what gets saved: the preset sees what the camera saw.
#[test]
fn saving_the_active_camera_view_stores_what_the_camera_sees() {
    let mut s = session(640, 360);
    s.execute("layer.newCamera", json!({"position": [100.0, 50.0, -600.0], "poi": [320.0, 180.0, 0.0]})).unwrap();
    assert_eq!(current(&s), View3D::ActiveCamera);
    let seen = s.execute("view.get3D", json!({})).unwrap()["camera"].clone();
    let v3 = |v: &serde_json::Value| [v[0].as_f64().unwrap(), v[1].as_f64().unwrap(), v[2].as_f64().unwrap()];
    let id = save(&mut s, "Cam");
    s.execute("view.applyPreset", json!({"id": id})).unwrap();
    let c = shown(&s);
    assert!(near([c.eye.x, c.eye.y, c.eye.z], v3(&seen["eye"]), 1e-6), "eye {:?} vs {seen}", c.eye);
    let f = c.forward();
    assert!(near([f.x, f.y, f.z], v3(&seen["forward"]), 1e-9), "forward {f:?} vs {seen}");
    assert!((c.zoom - seen["zoom"].as_f64().unwrap()).abs() < 1e-6 && c.ortho == seen["ortho"].as_bool().unwrap());
}

/// With a camera picked by name for the view, that camera is what the view shows, so it is what
/// gets saved, not the comp's topmost camera.
#[test]
fn saving_a_view_through_a_picked_camera_stores_that_camera() {
    let mut s = session(640, 360);
    let new_camera =
        |s: &mut Session, x: f64| s.execute("layer.newCamera", json!({"position": [x, 50.0, -600.0], "poi": [320.0, 180.0, 0.0]})).unwrap()["layer"].clone();
    let picked = new_camera(&mut s, 100.0);
    new_camera(&mut s, 500.0);
    s.execute("view.set3DView", json!({"view": "activeCamera", "layer": picked})).unwrap();
    let seen = s.execute("view.get3D", json!({})).unwrap()["camera"].clone();
    assert!((seen["eye"][0].as_f64().unwrap() - 100.0).abs() < 1e-6, "the view looks through the picked camera: {seen}");
    let id = save(&mut s, "Picked");
    s.execute("view.applyPreset", json!({"id": id})).unwrap();
    let c = shown(&s);
    assert!((c.eye.x - 100.0).abs() < 1e-6, "eye {:?} vs {seen}", c.eye);
}

/// A preset saved from a camera rolled a quarter turn shows the picture rolled, and the pan tool
/// still moves that picture the way the pointer goes: a horizontal drag moves it sideways on
/// screen, Pan Under Cursor and the plain pan alike.
#[test]
fn a_pan_moves_a_rolled_preset_s_picture_with_the_pointer() {
    let mut s = session(640, 360);
    let cam = s.execute("layer.newCamera", json!({"position": [320.0, 180.0, -800.0], "poi": [320.0, 180.0, 0.0]})).unwrap()["layer"].clone();
    s.execute("prop.set", json!({"layer": cam, "path": "transform/rotation", "value": 90.0})).unwrap();
    let id = save(&mut s, "Rolled");
    s.execute("view.applyPreset", json!({"id": id})).unwrap();
    let d = shown(&s).down();
    assert!(d.y.abs() < 0.1, "the preset's picture is rolled: down {d:?}");
    let poi = vec3(320.0, 180.0, 0.0);
    for mode in [Some("cursor"), None] {
        let before = shown(&s).project(640.0, 360.0, poi).unwrap();
        let mut p = json!({"dx": 40.0, "dy": 0.0});
        if let Some(m) = mode {
            p["mode"] = json!(m);
        }
        s.execute("camera.pan", p).unwrap();
        let after = shown(&s).project(640.0, 360.0, poi).unwrap();
        let (mx, my) = (after.x - before.x, after.y - before.y);
        assert!(mx > 20.0 && my.abs() < 0.1 * mx, "{mode:?}: a drag to the right moves the picture right, not down: by {mx}, {my}");
    }
}

/// A preset is kept relative to the comp: the same orbit of the Default view in a comp of
/// another size lands where the preset does there.
#[test]
fn a_preset_gives_the_same_angle_in_a_comp_of_another_size() {
    let mut s = session(1920, 1080);
    s.execute("view.3d.default", json!({})).unwrap();
    s.execute("camera.orbit", json!({"yaw": 30.0, "pitch": -15.0})).unwrap();
    let id = save(&mut s, "Wide");
    s.execute("comp.new", json!({"name": "Reel", "width": 1080, "height": 1920, "duration": 2})).unwrap();
    s.execute("view.3d.default", json!({})).unwrap();
    s.execute("camera.orbit", json!({"yaw": 30.0, "pitch": -15.0})).unwrap();
    let there = vs(&s).cam(View3D::Default, 1080.0, 1920.0);
    // Switching straight to it gives the comp its saved angle too.
    s.execute("view.set3DView", json!({"view": format!("preset{id}")})).unwrap();
    assert_eq!(current(&s), View3D::Preset(id));
    assert!(same_cam(&vs(&s).cam(View3D::Preset(id), 1080.0, 1920.0), &there));
    assert!(s.execute("view.set3DView", json!({"view": "preset999"})).is_err(), "no such preset");
}

/// A preset keeps its picture, relative to the comp, in a comp of another size: a point at the
/// same place relative to the comp lands at the same place relative to the comp's width on
/// screen. This holds for a flat (orthographic) preset as for a perspective one.
#[test]
fn a_preset_keeps_its_picture_in_a_comp_of_another_size_also_a_flat_one() {
    let ((wa, ha), (wb, hb)) = ((1920.0, 1080.0), (1080.0, 1920.0));
    let (ua, ub) = (effectcraft_geom::default_camera_zoom(wa), effectcraft_geom::default_camera_zoom(wb));
    // Points around the comp centre, in units of the default camera's zoom for the comp width.
    let points = [vec3(-0.3, -0.2, 0.0), vec3(0.3, 0.2, 0.0), vec3(0.1, -0.15, -0.2)];
    let framing: [(&str, &str, serde_json::Value); 4] = [
        ("view.3d.top", "camera.dolly", json!({"amount": 200.0})),
        ("view.3d.top", "camera.pan", json!({"dx": 40.0, "dy": -25.0})),
        ("view.3d.default", "camera.orbit", json!({"yaw": 20.0, "pitch": -10.0})),
        ("view.3d.default", "camera.pan", json!({"dx": 40.0, "dy": -25.0})),
    ];
    for view in ["view.3d.top", "view.3d.default"] {
        let mut s = session(1920, 1080);
        s.execute(view, json!({})).unwrap();
        for (_, cmd, p) in framing.iter().filter(|f| f.0 == view) {
            s.execute(cmd, p.clone()).unwrap();
        }
        let a = shown(&s);
        let id = save(&mut s, "P");
        new_comp(&mut s, 1080, 1920);
        s.execute("view.applyPreset", json!({"id": id})).unwrap();
        let b = shown(&s);
        assert_eq!(a.ortho, view == "view.3d.top");
        assert_eq!(b.ortho, a.ortho);
        for p in points {
            let sa = a.project(wa, ha, vec3(wa / 2.0, ha / 2.0, 0.0) + p * ua).unwrap();
            let sb = b.project(wb, hb, vec3(wb / 2.0, hb / 2.0, 0.0) + p * ub).unwrap();
            let (xa, ya) = ((sa.x - wa / 2.0) / wa, (sa.y - ha / 2.0) / wa);
            let (xb, yb) = ((sb.x - wb / 2.0) / wb, (sb.y - hb / 2.0) / wb);
            assert!((xa - xb).abs() < 1e-9 && (ya - yb).abs() < 1e-9, "{view} {p:?}: ({xa}, {ya}) of comp A's width, ({xb}, {yb}) of B's");
        }
    }
}

/// Updating a preset moves it in every comp that shows it, at each comp's size.
#[test]
fn updating_a_preset_moves_it_in_every_comp() {
    let mut s = session(640, 360);
    let a = s.active_comp_id().unwrap();
    s.execute("view.3d.default", json!({})).unwrap();
    s.execute("camera.orbit", json!({"yaw": 20.0})).unwrap();
    let id = save(&mut s, "Hero");
    s.execute("view.applyPreset", json!({"id": id})).unwrap();
    s.execute("comp.new", json!({"name": "B", "width": 1280, "height": 720, "duration": 2})).unwrap();
    let b = s.active_comp_id().unwrap();
    s.execute("view.applyPreset", json!({"id": id})).unwrap();
    let in_b = vs(&s).cam(View3D::Preset(id), 1280.0, 720.0);
    s.execute("comp.open", json!({"comp": a.0})).unwrap();
    s.execute("camera.orbit", json!({"yaw": 40.0, "comp": a.0})).unwrap();
    s.execute("view.updatePreset", json!({"comp": a.0})).unwrap();
    let vb = &s.state.views3d[&b];
    assert!(!vb.is_changed(View3D::Preset(id)));
    assert!(!same_cam(&vb.cam(View3D::Preset(id), 1280.0, 720.0), &in_b), "comp B shows the new angle");
}

/// A preset whose view was not moved keeps its picture when its comp changes size, as a built-in
/// view does: it shows what picking it again shows there, however the size changed (Composition
/// Settings, Scale Composition, a crop, undoing one). A moved preset's view stays where it was put.
#[test]
fn a_preset_follows_its_comp_to_another_size_unless_it_was_moved() {
    let mut s = session(640, 360);
    let cid = s.active_comp_id().unwrap();
    let layer = s.project.comp(cid).unwrap().layers.iter().next().unwrap().id.0;
    let size = |s: &Session| s.project.comp(cid).map(|c| (c.width as f64, c.height as f64)).unwrap();
    s.execute("view.3d.default", json!({})).unwrap();
    s.execute("camera.orbit", json!({"yaw": 30.0, "pitch": -15.0})).unwrap();
    s.execute("camera.pan", json!({"dx": 40.0, "dy": -25.0})).unwrap();
    let id = save(&mut s, "Hero");
    let v = View3D::Preset(id);
    s.execute("view.applyPreset", json!({"id": id})).unwrap();
    let resizes = [
        ("comp.settings", json!({"width": 1280, "height": 720})),
        ("comp.scale", json!({"factor": 0.5})),
        ("comp.cropToLayerBounds", json!({"layers": [layer]})),
        ("edit.undo", json!({})),
    ];
    let mut left_behind = vec![];
    for (cmd, p) in resizes {
        let before = size(&s);
        s.execute(cmd, p).unwrap();
        let (w, h) = size(&s);
        assert_ne!((w, h), before, "{cmd} changes the comp's size");
        let followed = vs(&s).cam(v, w, h);
        assert!(!vs(&s).is_changed(v), "{cmd}: the preset was not moved");
        s.execute("view.applyPreset", json!({"id": id})).unwrap();
        let picked = vs(&s).cam(v, w, h);
        if !same_cam(&followed, &picked) {
            left_behind.push(format!("{cmd}, now {w}x{h}: looks at {:?}, picked again at {:?}", followed.poi, picked.poi));
        }
    }
    assert!(left_behind.is_empty(), "the preset stays framed for the old size after {left_behind:#?}");
    s.execute("camera.orbit", json!({"yaw": 10.0})).unwrap();
    let (w, h) = size(&s);
    let moved = vs(&s).cam(v, w, h);
    s.execute("comp.settings", json!({"width": 1280, "height": 720})).unwrap();
    assert!(vs(&s).is_changed(v), "a moved preset is still marked as moved");
    assert!(same_cam(&vs(&s).cam(v, 1280.0, 720.0), &moved), "and its view stays where it was put");
}

/// A camera written for a preset's view that equals the preset's angle is no move:
/// `view.set3DViewCamera` naming only the view writes one. The view is not marked as moved, and it
/// still follows its comp to another size. Breaks if the refit (`fit_bases_to_comps`) replaces
/// the preset's angle and leaves in place a view camera equal to the old one.
#[test]
fn a_preset_whose_view_camera_was_set_without_a_move_still_follows_its_comp() {
    let mut s = session(640, 360);
    s.execute("view.3d.default", json!({})).unwrap();
    s.execute("camera.orbit", json!({"yaw": 30.0, "pitch": -15.0})).unwrap();
    s.execute("camera.pan", json!({"dx": 40.0, "dy": -25.0})).unwrap();
    let id = save(&mut s, "Hero");
    let v = View3D::Preset(id);
    s.execute("view.applyPreset", json!({"id": id})).unwrap();
    s.execute("view.set3DViewCamera", json!({"view": format!("preset{id}")})).unwrap();
    assert!(!vs(&s).is_changed(v), "naming the view moves nothing");
    s.execute("comp.settings", json!({"width": 1280, "height": 720})).unwrap();
    let followed = vs(&s).cam(v, 1280.0, 720.0);
    assert!(!vs(&s).is_changed(v), "the preset was not moved, so the resize does not mark it as moved");
    s.execute("view.applyPreset", json!({"id": id})).unwrap();
    let picked = vs(&s).cam(v, 1280.0, 720.0);
    assert!(same_cam(&followed, &picked), "it looks at {:?}, picked again at {:?}", followed.poi, picked.poi);
}

/// Picking a preset by command shows its saved angle, as its menu row does, also after its view
/// was moved: `view.set3DView` and `view.setPaneView` (the main view or a side pane) drop the
/// move. Going back with Switch to Last 3D View is no pick: it shows the view as it was left.
#[test]
fn picking_a_moved_preset_by_command_shows_its_saved_angle() {
    let mut s = session(1280, 720);
    s.execute("view.3d.default", json!({})).unwrap();
    s.execute("camera.orbit", json!({"yaw": 30.0, "pitch": -15.0})).unwrap();
    let id = save(&mut s, "Hero");
    let v = View3D::Preset(id);
    s.execute("view.applyPreset", json!({"id": id})).unwrap();
    let saved = vs(&s).cam(v, 1280.0, 720.0);
    let picks = [
        ("view.set3DView", json!({"view": v.id()})),
        ("view.setPaneView", json!({"pane": 0, "view": v.id()})),
        ("view.setPaneView", json!({"pane": 2, "view": v.id()})),
    ];
    let mut kept_the_move = vec![];
    for (cmd, p) in picks {
        s.execute("view.applyPreset", json!({"id": id})).unwrap();
        s.execute("camera.orbit", json!({"yaw": 20.0})).unwrap();
        let moved = vs(&s).cam(v, 1280.0, 720.0);
        assert!(!same_cam(&moved, &saved), "the orbit moves the preset's view");
        s.execute("view.3d.front", json!({})).unwrap();
        s.execute("view.3d.last", json!({})).unwrap();
        assert!(same_cam(&vs(&s).cam(v, 1280.0, 720.0), &moved), "Last 3D View shows it as it was left");
        s.execute("view.3d.front", json!({})).unwrap();
        s.execute(cmd, p.clone()).unwrap();
        if vs(&s).is_changed(v) || !same_cam(&vs(&s).cam(v, 1280.0, 720.0), &saved) {
            kept_the_move.push(format!("{cmd} {p}"));
        }
    }
    assert!(kept_the_move.is_empty(), "a pick shows the saved angle; these kept the move: {kept_the_move:?}");
}

/// Deleting a preset sends every view showing it, in every comp, to Default.
#[test]
fn deleting_a_preset_moves_its_views_to_default() {
    let mut s = session(640, 360);
    let a = s.active_comp_id().unwrap();
    s.execute("view.3d.default", json!({})).unwrap();
    s.execute("camera.orbit", json!({"yaw": 20.0})).unwrap();
    let id = save(&mut s, "Hero");
    s.execute("view.applyPreset", json!({"id": id})).unwrap();
    s.execute("view.setPaneView", json!({"pane": 2, "view": format!("preset{id}")})).unwrap();
    s.execute("view.splitLockedViewer", json!({})).unwrap();
    s.execute("comp.new", json!({"name": "B", "duration": 2})).unwrap();
    let b = s.active_comp_id().unwrap();
    s.execute("view.applyPreset", json!({"id": id})).unwrap();
    s.execute("view.3d.front", json!({})).unwrap();
    assert_eq!(s.state.views3d[&b].last, View3D::Preset(id));
    s.execute("view.deletePreset", json!({"id": id})).unwrap();
    let (va, vb) = (&s.state.views3d[&a], &s.state.views3d[&b]);
    assert_eq!((va.current, va.pane(1)), (View3D::Default, View3D::Default));
    assert_eq!(vb.last, View3D::Default);
    assert_eq!(s.state.locked_viewer.map(|l| l.view), Some(View3D::Default), "the locked viewer too");
    assert!(!va.bases.contains_key(&View3D::Preset(id)) && !vb.bases.contains_key(&View3D::Preset(id)));
    assert!(s.execute("view.applyPreset", json!({"id": id})).is_err());
}

/// A preset has no command a key could run: the shortcut menu says so.
#[test]
fn a_preset_takes_no_3d_view_shortcut() {
    let mut s = session(640, 360);
    let id = save(&mut s, "Hero");
    s.execute("view.applyPreset", json!({"id": id})).unwrap();
    assert!(s.execute("view.assign3dShortcut", json!({"slot": "F10"})).is_err());
    let cx = Default::default();
    assert_eq!(crate::menus::submenu_label(&s, "Assign Shortcut to 3D View", &cx), "Assign Shortcut to “Hero”");
    let (entries, placeholder) = crate::menus::dynamic(&s, "view3dShortcuts", &cx);
    assert!(entries.is_empty() && placeholder.is_some());
    s.execute("view.3d.front", json!({})).unwrap();
    assert!(!crate::menus::dynamic(&s, "view3dShortcuts", &cx).0.is_empty());
}

/// Presets live in the settings: they persist, survive Reset All, and a broken entry in a
/// hand-edited settings file is dropped on load without losing the others.
#[test]
fn view_presets_persist_survive_reset_all_and_skip_broken_entries() {
    use crate::config::{ConfigStore, MemoryConfig};
    use crate::prefs::{PREFS_FILE, Prefs};
    let store = std::sync::Arc::new(MemoryConfig::default());
    let mut s = Session { config: Some(store.clone()), ..Default::default() };
    s.execute("comp.new", json!({"name": "C", "width": 640, "height": 360, "duration": 2})).unwrap();
    s.execute("view.3d.default", json!({})).unwrap();
    save(&mut s, "Hero");
    s.execute("view.3d.top", json!({})).unwrap();
    save(&mut s, "Plan");
    let mut s2 = Session { config: Some(store.clone()), ..Default::default() };
    s2.load_settings();
    assert_eq!(s2.prefs.view_presets, s.prefs.view_presets);
    s2.execute("prefs.reset", json!({})).unwrap();
    s2.execute("prefs.reset", json!({"page": "3d"})).unwrap();
    assert_eq!(s2.prefs.view_presets.len(), 2, "Reset All and resetting the 3D page keep the presets");
    let mut v: serde_json::Value = serde_json::from_str(&store.read(PREFS_FILE).unwrap()).unwrap();
    let list = v["viewPresets"].as_array_mut().unwrap();
    let first = list[0].clone();
    // Each with an id of its own, so only its camera can get it dropped.
    let cam = |id: u32, name: &str, eye: [f64; 3], down: [f64; 3], zoom: f64| json!({"id": id, "name": name, "eye": eye, "poi": [0.0, 0.0, 0.0], "down": down, "zoom": zoom});
    list.extend([
        cam(21, "Negative zoom", [0.0, 0.0, -1.0], [0.0, 1.0, 0.0], -1.0),
        cam(22, "No direction", [0.0, 0.0, 0.0], [0.0, 1.0, 0.0], 1.0),
        cam(23, "Down along the sight", [0.0, -1.0, 0.0], [0.0, 1.0, 0.0], 1.0),
        cam(24, "No down", [0.0, 0.0, -1.0], [0.0, 0.0, 0.0], 1.0),
    ]);
    list.push(json!({"id": 10, "name": 7}));
    let mut twin = first;
    twin["name"] = json!("Same id");
    list.push(twin);
    let back = Prefs::from_json(&v.to_string());
    assert_eq!(back.view_presets.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["Hero", "Plan"]);
}

/// The first preset saved into a fresh settings folder (no settings file yet) writes only the
/// presets: a setting changed in an open Settings dialog and not confirmed is not stored with
/// them, so Cancel keeps it undone after a restart.
#[test]
fn the_first_preset_saved_writes_no_unconfirmed_setting() {
    use crate::config::{ConfigStore, MemoryConfig};
    use crate::prefs::{PREFS_FILE, Prefs};
    let store = std::sync::Arc::new(MemoryConfig::default());
    let mut s = Session { config: Some(store.clone()), ..Default::default() };
    s.load_settings();
    assert!(store.read(PREFS_FILE).is_none(), "no settings file yet");
    new_comp(&mut s, 640, 360);
    // The Settings dialog applies a change live; OK would save it, Cancel takes it back.
    let committed = s.prefs.three_d.show_reference_axes;
    s.prefs.three_d.show_reference_axes = !committed;
    save(&mut s, "Hero");
    let file = Prefs::from_json(&store.read(PREFS_FILE).expect("the preset is saved"));
    assert_eq!(file.view_presets, s.prefs.view_presets, "the presets are stored");
    assert_eq!(file.three_d.show_reference_axes, committed, "the unconfirmed change is not");
}

/// Preset views are stored by name, also as keys of the view cameras: the editor state
/// (`editor.state`, which scripts and the control channel read) keeps showing every comp's views,
/// and reads back the same; the built-in views keep their stored names.
#[test]
fn preset_views_round_trip_through_the_editor_state() {
    let mut s = session(640, 360);
    let id = save(&mut s, "Hero");
    s.execute("view.applyPreset", json!({"id": id})).unwrap();
    s.execute("camera.orbit", json!({"yaw": 5.0})).unwrap();
    let state = s.execute("editor.state", json!({})).unwrap();
    let cid = s.active_comp_id().unwrap().0.to_string();
    let views = &state["views3d"][&cid];
    assert_eq!(views["current"], json!(format!("Preset{id}")), "{state:.300}");
    let back: Views3D = serde_json::from_value(views.clone()).unwrap();
    assert_eq!(back, vs(&s));
    assert!(back.cams.contains_key(&View3D::Preset(id)) && back.bases.contains_key(&View3D::Preset(id)));
    let old: Views3D = serde_json::from_value(json!({"current": "Custom2", "last": "Front"})).unwrap();
    assert_eq!((old.current, old.last), (View3D::Custom2, View3D::Front));
}

/// Two running copies of the app, sharing one settings folder.
fn two_copies() -> (std::sync::Arc<crate::config::MemoryConfig>, Session, Session) {
    let store = std::sync::Arc::new(crate::config::MemoryConfig::default());
    let copy = || {
        let mut s = Session { config: Some(store.clone()), ..Default::default() };
        s.load_settings();
        new_comp(&mut s, 640, 360);
        s.execute("view.3d.default", json!({})).unwrap();
        s
    };
    let (a, b) = (copy(), copy());
    (store, a, b)
}

fn stored_names(store: &crate::config::MemoryConfig) -> Vec<String> {
    use crate::config::ConfigStore;
    let text = store.read(crate::prefs::PREFS_FILE).unwrap();
    crate::prefs::Prefs::from_json(&text).view_presets.into_iter().map(|p| p.name).collect()
}

/// A copy of the app that read the settings before another one saved a preset keeps it: in its own
/// preset commands (which also give no id twice) and when it saves any other setting.
#[test]
fn two_running_copies_keep_each_others_presets() {
    let (store, mut a, mut b) = two_copies();
    let hero = save(&mut a, "Hero");
    assert_ne!(save(&mut b, "Side"), hero);
    assert_eq!(stored_names(&store), ["Hero", "Side"]);
    save(&mut a, "Third");
    b.execute("prefs.set", json!({"key": "general.recentItems", "value": 7})).unwrap();
    assert_eq!(stored_names(&store), ["Hero", "Side", "Third"], "another setting saved");
    a.execute("view.deletePreset", json!({"id": hero})).unwrap();
    assert!(b.execute("view.set3DView", json!({"view": format!("preset{hero}")})).is_err(), "deleted there");
    b.execute("view.renamePreset", json!({"id": hero + 1, "name": "Left side"})).unwrap();
    assert_eq!(stored_names(&store), ["Left side", "Third"], "the deleted preset does not come back");
    b.execute("prefs.set", json!({"key": "viewPresets", "value": []})).unwrap();
    assert!(stored_names(&store).is_empty(), "a list given by name is stored");
}

/// A preset another copy deleted leaves this one's views: an unmoved view goes to Default, a moved
/// one stays where it was put.
#[test]
fn a_preset_deleted_by_another_copy_keeps_a_moved_view() {
    let (_store, mut a, mut b) = two_copies();
    let (still, moved) = (save(&mut a, "Still"), save(&mut a, "Moved"));
    b.execute("view.setPaneView", json!({"position": 0, "view": format!("preset{still}")})).unwrap();
    b.execute("view.applyPreset", json!({"id": moved})).unwrap();
    b.execute("camera.orbit", json!({"yaw": 25.0})).unwrap();
    let cam = vs(&b).cam(View3D::Preset(moved), 640.0, 360.0);
    a.execute("view.deletePreset", json!({"id": still})).unwrap();
    a.execute("view.deletePreset", json!({"id": moved})).unwrap();
    b.execute("view.presets", json!({})).unwrap();
    assert_eq!(vs(&b).pane(0), View3D::Default);
    assert_eq!(current(&b), View3D::Preset(moved));
    assert!(same_cam(&vs(&b).cam(View3D::Preset(moved), 640.0, 360.0), &cam));
}

/// Updating or replacing a preset from one comp leaves another comp's moved view where it was put;
/// that comp's saved angle is the new one.
#[test]
fn a_new_preset_angle_leaves_another_comps_moved_view() {
    for replace in [false, true] {
        let mut s = session(640, 360);
        let a = s.active_comp_id().unwrap();
        s.execute("view.3d.default", json!({})).unwrap();
        let id = save(&mut s, "Hero");
        new_comp(&mut s, 640, 360);
        let b = s.active_comp_id().unwrap();
        s.execute("view.applyPreset", json!({"id": id})).unwrap();
        s.execute("camera.orbit", json!({"yaw": 15.0})).unwrap();
        let in_b = vs(&s).cam(View3D::Preset(id), 640.0, 360.0);
        s.execute("comp.open", json!({"comp": a.0})).unwrap();
        s.execute("view.applyPreset", json!({"id": id})).unwrap();
        s.execute("camera.orbit", json!({"yaw": 40.0})).unwrap();
        if replace {
            s.execute("view.savePreset", json!({"name": "Hero", "replace": true})).unwrap();
        } else {
            s.execute("view.updatePreset", json!({})).unwrap();
        }
        let v = View3D::Preset(id);
        assert!(!vs(&s).is_changed(v), "the comp it was saved from shows the new angle");
        let other = &s.state.views3d[&b];
        assert!(other.is_changed(v), "replace: {replace}");
        assert!(same_cam(&other.cam(v, 640.0, 360.0), &in_b), "replace: {replace}");
        assert!(same_cam(&other.bases[&v], &vs(&s).cam(v, 640.0, 360.0)), "replace: {replace}");
    }
}

/// `prefs.set` cannot make a deleted preset's id be given again.
#[test]
fn prefs_set_cannot_lower_the_next_preset_id() {
    let mut s = session(640, 360);
    s.execute("view.3d.default", json!({})).unwrap();
    let id = save(&mut s, "Hero");
    s.execute("view.deletePreset", json!({"id": id})).unwrap();
    s.execute("prefs.set", json!({"key": "viewPresetNextId", "value": 1})).unwrap();
    assert_ne!(save(&mut s, "Side"), id);
}

/// Two running copies. Copy B shows the preset "Hero", not moved; copy A, which also saved "Side",
/// then deletes "Hero". Returns B, Hero's id and the camera B shows.
fn shown_then_deleted_elsewhere() -> (Session, u32, ViewCam) {
    let (_store, mut a, mut b) = two_copies();
    a.execute("camera.orbit", json!({"yaw": 30.0})).unwrap();
    let hero = save(&mut a, "Hero");
    b.execute("view.applyPreset", json!({"id": hero})).unwrap();
    let cam = shown_cam(&b);
    save(&mut a, "Side");
    a.execute("view.deletePreset", json!({"id": hero})).unwrap();
    (b, hero, cam)
}

/// What the active view of a 640x360 comp shows.
fn shown_cam(s: &Session) -> ViewCam {
    vs(s).cam(current(s), 640.0, 360.0)
}

fn stored_cam(s: &Session, id: u32) -> ViewCam {
    let preset = s.prefs.view_presets.iter().find(|p| p.id == id).unwrap();
    crate::cmd::view_presets::preset_cam(preset, 640.0, 360.0)
}

/// A save refused for a name another copy saved leaves the shown angle on screen, so the Replace
/// that follows stores it, also when the shown preset was deleted elsewhere.
#[test]
fn a_refused_save_leaves_the_angle_to_replace_with() {
    let (mut b, hero, shown) = shown_then_deleted_elsewhere();
    assert!(b.execute("view.savePreset", json!({"name": "Side"})).is_err());
    assert_eq!(current(&b), View3D::Preset(hero));
    assert!(same_cam(&shown_cam(&b), &shown), "still on screen");
    // (the dialog reads this list to offer Replace)
    assert!(b.prefs.view_presets.iter().any(|p| p.name == "Side"));
    let id = b.execute("view.savePreset", json!({"name": "Side", "replace": true})).unwrap()["id"].as_u64().unwrap() as u32;
    assert!(same_cam(&stored_cam(&b, id), &shown));
    assert_eq!(current(&b), View3D::Preset(id));
    assert!(b.prefs.view_presets.iter().all(|p| p.id != hero), "the deleted preset is not made again");
}

/// Save as Preset on a view whose preset another copy deleted shows the new preset, moved or not,
/// also when an earlier command already noticed the deletion: the angle saved stays on screen.
#[test]
fn saving_a_preset_deleted_by_another_copy_shows_the_new_one() {
    for (moved, noticed) in [(false, false), (true, false), (true, true)] {
        let case = format!("moved: {moved}, noticed: {noticed}");
        let (mut b, _, mut shown) = shown_then_deleted_elsewhere();
        if moved {
            b.state.views3d.values_mut().for_each(|vs| {
                let mut cam = shown;
                cam.eye[0] += 100.0;
                vs.cams.insert(vs.current, cam);
            });
            shown = shown_cam(&b);
        }
        if noticed {
            assert!(b.execute("view.updatePreset", json!({})).is_err(), "{case}");
        }
        let id = save(&mut b, "New");
        assert_eq!(current(&b), View3D::Preset(id), "{case}");
        assert!(same_cam(&shown_cam(&b), &shown), "{case}");
    }
}

/// The locked viewer on a preset another copy deleted keeps a moved view and leaves an unmoved one.
#[test]
fn the_locked_viewer_keeps_a_moved_view_of_a_preset_deleted_elsewhere() {
    for moved in [false, true] {
        let (_store, mut a, mut b) = two_copies();
        let hero = save(&mut a, "Hero");
        b.execute("view.applyPreset", json!({"id": hero})).unwrap();
        if moved {
            b.execute("camera.orbit", json!({"yaw": 25.0})).unwrap();
        }
        b.execute("view.splitLockedViewer", json!({})).unwrap();
        a.execute("view.deletePreset", json!({"id": hero})).unwrap();
        b.execute("view.presets", json!({})).unwrap();
        let expected = if moved { View3D::Preset(hero) } else { View3D::Default };
        assert_eq!(b.state.locked_viewer.map(|l| l.view), Some(expected), "moved: {moved}");
    }
}

/// A project that names a preset the settings don't hold opens that view at Default: one deleted,
/// or saved on a machine whose id is another preset here. The same preset is kept, with a new
/// angle or a new name.
#[test]
fn a_project_opens_views_of_presets_it_does_not_know_at_default() {
    let machine = || {
        let store = std::sync::Arc::new(crate::config::MemoryConfig::default());
        let mut s = Session { config: Some(store), ..Default::default() };
        s.load_settings();
        new_comp(&mut s, 640, 360);
        s.execute("view.3d.default", json!({})).unwrap();
        s
    };
    let mut there = machine();
    there.execute("camera.orbit", json!({"yaw": 30.0})).unwrap();
    let id = save(&mut there, "Hero");
    there.execute("view.applyPreset", json!({"id": id})).unwrap();
    there.execute("view.setPaneView", json!({"pane": 1, "view": format!("preset{id}")})).unwrap();
    let cid = there.active_comp_id().unwrap();
    let angle = shown_cam(&there);
    let open = |into: &mut Session| {
        into.replace_project((*there.project).clone(), None);
        into.restore_view(&there.saved_view());
        into.state.views3d[&cid].clone()
    };
    let v = View3D::Preset(id);
    // No such preset, and a different preset under the same id.
    let mut none = machine();
    let mut other = machine();
    assert_eq!(save(&mut other, "Plan"), id);
    for (case, s) in [("no preset", &mut none), ("another preset", &mut other)] {
        let got = open(s);
        assert_eq!((got.current, got.pane(0)), (View3D::Default, View3D::Default), "{case}");
        assert!(!got.bases.contains_key(&v) && !got.cams.contains_key(&v), "{case}");
    }
    // The same angle under another name.
    let mut renamed = machine();
    renamed.execute("camera.orbit", json!({"yaw": 30.0})).unwrap();
    assert_eq!(save(&mut renamed, "Main"), id);
    assert_eq!(open(&mut renamed).current, v);
    // The same name with another angle: the preset's angle now.
    let mut updated = machine();
    updated.execute("camera.orbit", json!({"yaw": -50.0})).unwrap();
    assert_eq!(save(&mut updated, "Hero"), id);
    let got = open(&mut updated);
    assert_eq!(got.current, v);
    assert!(same_cam(&got.cam(v, 640.0, 360.0), &stored_cam(&updated, id)));
    assert!(!same_cam(&got.cam(v, 640.0, 360.0), &angle));
    // A session without a settings store has no presets to check against: it keeps the views.
    let mut bare = Session::default();
    assert_eq!(open(&mut bare).current, v);
    // The web app's restore, of the state as its snapshot stores it, does the same.
    let snapshot = serde_json::to_value(&there.state).unwrap();
    none.restore_editor_state(serde_json::from_value(snapshot).unwrap());
    assert_eq!(none.state.views3d[&cid].current, View3D::Default);
}

/// A session with no settings store keeps a project's preset views also when it has presets of its
/// own: a new one takes none of their ids, and one saved before the project was opened moves to
/// another id.
#[test]
fn without_a_settings_store_a_preset_takes_no_id_a_projects_views_name() {
    let mut there = session(640, 360);
    there.execute("view.3d.default", json!({})).unwrap();
    there.execute("camera.orbit", json!({"yaw": 30.0})).unwrap();
    let hero = save(&mut there, "Hero");
    there.execute("view.applyPreset", json!({"id": hero})).unwrap();
    there.execute("view.setPaneView", json!({"pane": 1, "view": format!("preset{hero}")})).unwrap();
    let cid = there.active_comp_id().unwrap();
    let v = View3D::Preset(hero);
    let angle = shown_cam(&there);
    for saved_first in [false, true] {
        let case = format!("saved first: {saved_first}");
        let mut bare = session(640, 360);
        let mut own = saved_first.then(|| save(&mut bare, "Plan"));
        bare.replace_project((*there.project).clone(), None);
        bare.restore_view(&there.saved_view());
        if own.is_none() {
            bare.execute("view.3d.top", json!({})).unwrap();
            own = Some(save(&mut bare, "Plan"));
        }
        let list = bare.execute("view.presets", json!({})).unwrap();
        assert_eq!(list.as_array().unwrap().len(), 1, "{case}");
        assert_ne!(list[0]["id"], json!(hero), "{case}");
        if !saved_first {
            assert_eq!(list[0]["id"], json!(own), "{case}");
        }
        let got = bare.state.views3d[&cid].clone();
        assert_eq!(got.pane(0), v, "{case}");
        assert_eq!(got.preset_names[&v], "Hero", "{case}");
        assert!(same_cam(&got.cam(v, 640.0, 360.0), &angle), "{case}");
    }
}

/// A rename is the name the views carry into the project file.
#[test]
fn views_carry_their_presets_current_name() {
    let mut s = session(640, 360);
    let id = save(&mut s, "Hero");
    s.execute("view.applyPreset", json!({"id": id})).unwrap();
    assert_eq!(vs(&s).preset_names[&View3D::Preset(id)], "Hero");
    s.execute("view.renamePreset", json!({"id": id, "name": "Main"})).unwrap();
    assert_eq!(vs(&s).preset_names[&View3D::Preset(id)], "Main");
}

/// Update, rename and delete read the list again first, also as the first preset command after
/// another copy saved: that preset is not written away.
#[test]
fn update_rename_and_delete_keep_a_preset_another_copy_just_saved() {
    for cmd in ["view.updatePreset", "view.renamePreset", "view.deletePreset"] {
        let (store, mut a, mut b) = two_copies();
        let hero = save(&mut a, "Hero");
        b.execute("view.applyPreset", json!({"id": hero})).unwrap();
        b.execute("camera.orbit", json!({"yaw": 25.0})).unwrap();
        save(&mut a, "Side");
        b.execute(cmd, json!({"id": hero, "name": "Main"})).unwrap();
        assert!(stored_names(&store).contains(&"Side".to_string()), "{cmd}");
    }
}
