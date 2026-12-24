//! Essential Graphics: authoring controls, master properties (per-instance overrides, Push to
//! Comp, Revert), `.ectemplate` export/import, and Responsive Design — Time.

use effectcraft_project::essential;
use effectcraft_project::{ItemId, LayerId};
use effectcraft_time::Tick;
use serde_json::{Value, json};

use super::out_dir;
use crate::Session;
use crate::render::RenderOpts;

/// A "Card" comp (64×64): a white solid with a Fill effect (red) and a text layer; its Fill
/// colour, opacity and text are exposed. Returns (session, card comp, solid layer).
fn card() -> (Session, ItemId, u64, Value) {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Card", "width": 64, "height": 64, "frameRate": 30, "duration": 2})).unwrap();
    let card = s.active_comp_id().unwrap();
    let solid = s.execute("layer.newSolid", json!({"name": "BG", "color": "#ffffff"})).unwrap()["layer"].as_u64().unwrap();
    s.execute("effect.apply", json!({"layer": solid, "effect": "Fill"})).unwrap();
    let text = s.execute("layer.newText", json!({"text": "Hello"})).unwrap()["layer"].as_u64().unwrap();
    let color = s.execute("essential.addProperty", json!({"layer": solid, "path": "effects/#1/color", "name": "Card Color"})).unwrap();
    let opacity = s.execute("essential.addProperty", json!({"layer": solid, "path": "transform/opacity"})).unwrap();
    let g = s.execute("essential.addGroup", json!({"name": "Words"})).unwrap()["control"].as_u64().unwrap();
    let title = s.execute("essential.addProperty", json!({"layer": text, "path": "text/sourceText", "group": g})).unwrap();
    s.execute("essential.addComment", json!({"text": "Pick a colour"})).unwrap();
    s.execute("essential.setName", json!({"name": "Lower Card"})).unwrap();
    let ids = json!({
        "color": color["controls"][0], "opacity": opacity["controls"][0], "group": g, "title": title["controls"][0],
    });
    (s, card, solid, ids)
}

fn center(s: &Session, comp: ItemId) -> [f32; 4] {
    let img = s.render(comp, Tick::ZERO, RenderOpts::default());
    img.get(img.width as i64 / 2, img.height as i64 / 2)
}

#[test]
fn controls_are_listed_typed_and_editable() {
    let (mut s, card, solid, ids) = card();
    let l = s.execute("essential.list", json!({"supported": true})).unwrap();
    assert_eq!(l["name"], "Lower Card");
    let top: Vec<&str> = l["controls"].as_array().unwrap().iter().map(|c| c["kind"].as_str().unwrap()).collect();
    assert_eq!(top, ["property", "property", "group", "comment"]);
    assert_eq!(l["controls"][0]["name"], "Card Color");
    assert_eq!(l["controls"][0]["type"], "color");
    assert_eq!(l["controls"][1]["type"], "slider");
    assert_eq!(l["controls"][2]["children"][0]["type"], "text");
    assert!(l["supported"].as_array().unwrap().iter().any(|p| p["path"] == "transform/position" && p["type"] == "point"));
    assert!(l["supported"].as_array().unwrap().iter().any(|p| p["path"] == "transform/rotation" && p["type"] == "angle"));
    // Rename, move into the group, remove; all undoable.
    let opacity = ids["opacity"].as_u64().unwrap();
    s.execute("essential.rename", json!({"control": opacity, "name": "Fade"})).unwrap();
    s.execute("essential.move", json!({"control": opacity, "group": ids["group"], "index": 0})).unwrap();
    let l = s.execute("essential.list", json!({})).unwrap();
    assert_eq!(l["controls"][1]["children"][0]["name"], "Fade");
    s.execute("edit.undo", json!({})).unwrap();
    s.execute("edit.undo", json!({})).unwrap();
    let l = s.execute("essential.list", json!({})).unwrap();
    assert_eq!(l["controls"][1]["name"], "Opacity");
    s.execute("essential.remove", json!({"control": opacity})).unwrap();
    assert_eq!(s.execute("essential.list", json!({})).unwrap()["controls"].as_array().unwrap().len(), 3);
    // Unsupported properties are refused; adding the same property twice adds a mirror (or
    // nothing with `mirror: false`).
    s.execute("layer.addMask", json!({"layer": solid})).unwrap();
    assert!(s.execute("essential.addProperty", json!({"layer": solid, "path": "masks/#1/path"})).is_err());
    let again = s.execute("essential.addProperty", json!({"layer": solid, "path": "effects/#1/color", "mirror": false})).unwrap();
    assert_eq!(again["controls"], json!([]));
    let again = s.execute("essential.addProperty", json!({"layer": solid, "path": "effects/#1/color"})).unwrap();
    assert_eq!(again["mirrors"], again["controls"]);
    s.execute("edit.undo", json!({})).unwrap();
    // Dropdown Menu Control: its items are editable and it becomes a dropdown control.
    s.execute("effect.apply", json!({"layer": solid, "effect": "Dropdown Menu Control"})).unwrap();
    s.execute("effect.editDropdown", json!({"layer": solid, "items": ["Small", "Medium", "Large", "Huge"]})).unwrap();
    let d = s.execute("essential.addProperty", json!({"layer": solid, "path": "effects/#2/menu"})).unwrap()["controls"][0].as_u64().unwrap();
    let l = s.execute("essential.list", json!({})).unwrap();
    let c = l["controls"].as_array().unwrap().iter().find(|c| c["id"] == d).unwrap().clone();
    assert_eq!(c["type"], "dropdown");
    let comp = s.project.comp(card).unwrap();
    let menu = comp.layer(LayerId(solid)).unwrap().props.prop("effects/#2/menu").unwrap();
    assert!(matches!(&menu.ui, effectcraft_project::ParamUi::Popup { options } if options.len() == 4 && options[3] == "Huge"));
}

#[test]
fn reverting_or_pushing_one_essential_control_never_acts_on_all_overrides() {
    let (mut s, card, _, ids) = card();
    s.execute("comp.new", json!({"name": "Main"})).unwrap();
    let layer = s.execute("layer.addItem", json!({"item": card.0})).unwrap()["layer"].as_u64().unwrap();
    s.execute("essential.set", json!({"layer": layer, "control": ids["color"], "value": [0.0, 0.0, 1.0, 1.0]})).unwrap();
    s.execute("essential.set", json!({"layer": layer, "control": ids["opacity"], "value": 55})).unwrap();
    let query = |s: &mut Session| s.execute("essential.instance", json!({"layer": layer})).unwrap();
    let before = query(&mut s);
    for command in ["essential.revert", "essential.pushToComp"] {
        assert!(s.execute_checked(command, json!({"layer": layer, "control": 1.5})).is_err());
        assert_eq!(query(&mut s), before, "{command} leaves both overrides intact");
    }

    let color = ids["color"].as_u64().unwrap() as f64;
    s.execute_checked("essential.revert", json!({"layer": layer, "control": color})).unwrap();
    let after = query(&mut s);
    assert_eq!(after["controls"][0]["overridden"], false);
    assert_eq!(after["controls"][1]["overridden"], true);
}

#[test]
fn master_properties_override_per_instance_push_and_revert() {
    let (mut s, card, solid, ids) = card();
    s.execute("comp.new", json!({"name": "Main", "width": 64, "height": 64, "frameRate": 30, "duration": 2})).unwrap();
    let main = s.active_comp_id().unwrap();
    let a = s.execute("layer.addItem", json!({"item": card.0})).unwrap()["layer"].as_u64().unwrap();
    let b = s.execute("layer.addItem", json!({"item": card.0})).unwrap()["layer"].as_u64().unwrap();
    // Both instances show the controls under Essential Properties.
    let inst = s.execute("essential.instance", json!({"layer": a})).unwrap();
    let names: Vec<&str> = inst["controls"].as_array().unwrap().iter().map(|c| c["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["Card Color", "Opacity", "Words", "Source Text", "Comment"]);
    assert_eq!(inst["controls"][0]["value"], json!([1.0, 0.0, 0.0, 1.0]));
    // Override the colour of the top instance (a = layer #2, b on top is #1).
    s.execute("layer.select", json!({"layers": [b]})).unwrap();
    s.execute("essential.set", json!({"layer": b, "control": ids["color"], "value": [0.0, 0.0, 1.0, 1.0]})).unwrap();
    let px = center(&s, main);
    assert!(px[2] > 0.99 && px[0] < 0.01, "instance b is blue: {px:?}");
    let inst_b = s.execute("essential.instance", json!({"layer": b})).unwrap();
    assert_eq!(inst_b["controls"][0]["overridden"], true);
    assert_eq!(s.execute("essential.instance", json!({"layer": a})).unwrap()["controls"][0]["overridden"], false);
    // The source comp is untouched; hiding b shows a still red.
    assert!(center(&s, card)[0] > 0.99);
    s.execute("layer.setSwitch", json!({"layer": b, "switch": "video", "value": false})).unwrap();
    let px = center(&s, main);
    assert!(px[0] > 0.99 && px[2] < 0.01, "instance a stays red: {px:?}");
    s.execute("edit.undo", json!({})).unwrap();
    // Editing the master property in the timeline (prop.set) also overrides.
    let path = inst_b["controls"][1]["path"].as_str().unwrap().to_string();
    assert!(path.starts_with("essential/"), "{path}");
    s.execute("prop.set", json!({"layer": a, "path": path, "value": 50})).unwrap();
    assert_eq!(s.execute("essential.instance", json!({"layer": a})).unwrap()["controls"][1]["overridden"], true);
    // A change to the source shows in instances that don't override it.
    s.execute("prop.set", json!({"comp": card.0, "layer": solid, "path": "transform/opacity", "value": 80})).unwrap();
    assert_eq!(s.execute("essential.instance", json!({"layer": b})).unwrap()["controls"][1]["value"], json!(80.0));
    assert_eq!(s.execute("essential.instance", json!({"layer": a})).unwrap()["controls"][1]["value"], json!(50.0));
    // Revert a's opacity.
    s.execute("essential.revert", json!({"layer": a, "control": ids["opacity"]})).unwrap();
    let inst = s.execute("essential.instance", json!({"layer": a})).unwrap();
    assert_eq!(inst["controls"][1]["overridden"], false);
    assert_eq!(inst["controls"][1]["value"], json!(80.0));
    // Push b's colour to the source comp: the override goes away and every instance is blue.
    s.execute("essential.pushToComp", json!({"layer": b})).unwrap();
    let src = s.project.comp(card).unwrap().layer(LayerId(solid)).unwrap().props.prop("effects/#1/color").unwrap().value.clone();
    assert_eq!(src.to_json(), json!([0.0, 0.0, 1.0, 1.0]));
    assert_eq!(s.execute("essential.instance", json!({"layer": b})).unwrap()["controls"][0]["overridden"], false);
    assert_eq!(s.execute("essential.instance", json!({"layer": a})).unwrap()["controls"][0]["value"], json!([0.0, 0.0, 1.0, 1.0]));
    // Undo restores the override and the red source.
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(s.execute("essential.instance", json!({"layer": b})).unwrap()["controls"][0]["overridden"], true);
    let src = s.project.comp(card).unwrap().layer(LayerId(solid)).unwrap().props.prop("effects/#1/color").unwrap().value.clone();
    assert_eq!(src.to_json(), json!([1.0, 0.0, 0.0, 1.0]));
    // Removing a control removes it from instances.
    s.execute("essential.remove", json!({"comp": card.0, "control": ids["color"]})).unwrap();
    let l = s.project.comp(main).unwrap().layer(LayerId(b)).unwrap().clone();
    assert!(essential::group(&l).unwrap().children.iter().all(|n| n.name() != "Card Color"));
}

#[test]
fn mirrored_and_linked_properties() {
    let (mut s, card, solid, ids) = card();
    let opacity = ids["opacity"].as_u64().unwrap();
    // A second solid whose opacity the Opacity control drives too.
    let bg2 = s.execute("layer.newSolid", json!({"name": "BG2", "color": "#00ff00"})).unwrap()["layer"].as_u64().unwrap();
    s.execute("essential.linkProperty", json!({"control": opacity, "layer": bg2, "path": "transform/opacity"})).unwrap();
    // Not the same kind of property; already driven.
    assert!(s.execute("essential.linkProperty", json!({"control": opacity, "layer": bg2, "path": "transform/position"})).is_err());
    assert!(s.execute("essential.linkProperty", json!({"control": ids["color"], "layer": bg2, "path": "transform/opacity"})).is_err());
    let opa = |s: &Session, l: u64| s.project.comp(card).unwrap().layer(LayerId(l)).unwrap().props.prop("transform/opacity").unwrap().value.as_f64();
    // The link follows the main property, and the main property follows the link.
    s.execute("prop.set", json!({"comp": card.0, "layer": solid, "path": "transform/opacity", "value": 40})).unwrap();
    assert_eq!(opa(&s, bg2), 40.0);
    s.execute("prop.set", json!({"comp": card.0, "layer": bg2, "path": "transform/opacity", "value": 70})).unwrap();
    assert_eq!(opa(&s, solid), 70.0);
    let l = s.execute("essential.list", json!({})).unwrap();
    let c = l["controls"].as_array().unwrap().iter().find(|c| c["id"] == opacity).unwrap().clone();
    assert_eq!(c["links"][0]["layer"], bg2);
    assert_eq!(c["links"][0]["path"], "transform/opacity");
    // Adding the Opacity again (into the Words group) mirrors it.
    let m = s.execute("essential.addProperty", json!({"layer": solid, "path": "transform/opacity", "group": ids["group"], "name": "Fade"})).unwrap();
    let mirror = m["mirrors"][0].as_u64().unwrap();
    let l = s.execute("essential.list", json!({})).unwrap();
    let mc = &l["controls"][2]["children"][1];
    assert_eq!((mc["id"].as_u64(), mc["kind"].as_str(), mc["of"].as_u64(), mc["name"].as_str()), (Some(mirror), Some("mirror"), Some(opacity), Some("Fade")));
    assert_eq!(mc["value"], json!(70.0));
    // A mirror of the mirror shows the same master; the linked solid also counts as present.
    let m2 = s.execute("essential.addMirror", json!({"control": mirror})).unwrap();
    assert_eq!(m2["of"], opacity);
    let again = s.execute("essential.addProperty", json!({"layer": bg2, "path": "transform/opacity"})).unwrap();
    assert_eq!(again["mirrors"].as_array().unwrap().len(), 1);
    s.execute("edit.undo", json!({})).unwrap();
    s.execute("edit.undo", json!({})).unwrap();
    // Instances: setting the mirror sets the master (and both links) for that instance only.
    s.execute("comp.new", json!({"name": "Main", "width": 64, "height": 64, "frameRate": 30, "duration": 2})).unwrap();
    let main = s.active_comp_id().unwrap();
    let a = s.execute("layer.addItem", json!({"item": card.0})).unwrap()["layer"].as_u64().unwrap();
    let inst = s.execute("essential.instance", json!({"layer": a})).unwrap();
    let find = |inst: &Value, id: u64| inst["controls"].as_array().unwrap().iter().find(|c| c["control"] == id).unwrap().clone();
    assert_eq!(find(&inst, mirror)["kind"], "mirror");
    s.execute("essential.set", json!({"layer": a, "control": mirror, "value": 20})).unwrap();
    let inst = s.execute("essential.instance", json!({"layer": a})).unwrap();
    assert_eq!((find(&inst, opacity)["value"].clone(), find(&inst, opacity)["overridden"].clone()), (json!(20.0), json!(true)));
    assert_eq!((find(&inst, mirror)["value"].clone(), find(&inst, mirror)["overridden"].clone()), (json!(20.0), json!(true)));
    // Rendered: both solids at 20 % (green BG2 on top of the red-filled solid).
    let px = center(&s, main);
    assert!((px[3] - (1.0 - 0.8 * 0.8)).abs() < 0.02, "{px:?}");
    assert_eq!(opa(&s, solid), 70.0, "the source comp keeps its value");
    // Setting the master updates the mirror.
    s.execute("essential.set", json!({"layer": a, "control": opacity, "value": 55})).unwrap();
    assert_eq!(find(&s.execute("essential.instance", json!({"layer": a})).unwrap(), mirror)["value"], json!(55.0));
    // Reverting the mirror reverts the master too.
    s.execute("essential.revert", json!({"layer": a, "control": mirror})).unwrap();
    let inst = s.execute("essential.instance", json!({"layer": a})).unwrap();
    assert_eq!((find(&inst, opacity)["overridden"].clone(), find(&inst, mirror)["value"].clone()), (json!(false), json!(70.0)));
    // Push to Comp from a mirror writes the master and its links.
    s.execute("essential.set", json!({"layer": a, "control": mirror, "value": 35})).unwrap();
    s.execute("essential.pushToComp", json!({"layer": a, "control": mirror})).unwrap();
    assert_eq!((opa(&s, solid), opa(&s, bg2)), (35.0, 35.0));
    // Saved and loaded with the project.
    let back = effectcraft_project::Project::from_json(&s.project.to_json()).unwrap();
    assert_eq!(back.comp(card).unwrap().essential, s.project.comp(card).unwrap().essential);
    // Unlink; removing the master removes its mirrors.
    s.execute("essential.unlinkProperty", json!({"comp": card.0, "control": opacity, "layer": bg2, "path": "transform/opacity"})).unwrap();
    s.execute("prop.set", json!({"comp": card.0, "layer": solid, "path": "transform/opacity", "value": 10})).unwrap();
    assert_eq!(opa(&s, bg2), 35.0);
    let r = s.execute("essential.remove", json!({"comp": card.0, "control": opacity})).unwrap();
    assert_eq!(r["mirrors"], json!([mirror]));
    let eg = s.project.comp(card).unwrap().essential.clone().unwrap();
    assert!(eg.find(mirror).is_none() && essential::group(s.project.comp(main).unwrap().layer(LayerId(a)).unwrap()).is_some());
}

#[test]
fn template_export_import_round_trip_with_overrides() {
    let dir = out_dir("ectemplate");
    let (mut s, card, _solid, ids) = card();
    let path = dir.join("Lower Card.ectemplate").to_string_lossy().to_string();
    let r = s.execute("essential.exportTemplate", json!({"comp": card.0, "path": path})).unwrap();
    assert_eq!(r["name"], "Lower Card");
    let info = s.execute("essential.templateInfo", json!({"path": path})).unwrap();
    assert_eq!(info["format"], "effectcraft-template");
    assert_eq!(info["width"], 64);
    let kinds: Vec<&str> = info["controls"].as_array().unwrap().iter().map(|c| c["kind"].as_str().unwrap()).collect();
    assert_eq!(kinds, ["property", "property", "group", "property", "comment"]);
    assert_eq!(info["controls"][3]["group"], ids["group"]);
    let entries = effectcraft_lottie::zip::read_stored(&std::fs::read(&path).unwrap());
    let names: Vec<&str> = entries.iter().map(|(n, _)| n.as_str()).collect();
    assert!(names.contains(&"manifest.json") && names.contains(&"project.ecproj") && names.contains(&"poster.png"), "{names:?}");

    // A fresh project imports it and gets an instance in its active comp.
    let mut t = Session::default();
    t.execute("comp.new", json!({"name": "Show", "width": 64, "height": 64, "frameRate": 30, "duration": 2})).unwrap();
    let show = t.active_comp_id().unwrap();
    t.execute("layer.newSolid", json!({"name": "Back", "color": "#00ff00"})).unwrap();
    let r = t.execute("essential.importTemplate", json!({"path": path})).unwrap();
    let tcomp = ItemId(r["comp"].as_u64().unwrap());
    let inst = r["layer"].as_u64().unwrap();
    assert_eq!(t.project.item(tcomp).unwrap().name, "Card");
    assert!(t.project.items.values().any(|i| i.is_folder() && i.name == "Lower Card"));
    // Ids were remapped consistently: the template comp's controls point at its own layers.
    let eg = t.project.comp(tcomp).unwrap().essential.clone().unwrap();
    for c in eg.flat() {
        if let essential::EgKind::Property { .. } = c.kind {
            assert!(essential::source_prop(&t.project, tcomp, c).is_some(), "{c:?}");
        }
    }
    let px = center(&t, show);
    assert!(px[0] > 0.99 && px[1] < 0.01, "the card renders red over green: {px:?}");
    // Override on the imported instance, then save/load keeps it.
    let color_ctl = eg.flat().iter().find(|c| c.name == "Card Color").unwrap().id;
    t.execute("essential.set", json!({"layer": inst, "control": color_ctl, "value": "#ffff00"})).unwrap();
    let px = center(&t, show);
    assert!(px[0] > 0.99 && px[1] > 0.99 && px[2] < 0.01, "yellow: {px:?}");
    let saved = effectcraft_project::Project::from_json(&t.project.to_json()).unwrap();
    let mut u = Session::default();
    u.replace_project(saved, None);
    u.open_comp(show);
    let px = center(&u, show);
    assert!(px[0] > 0.99 && px[1] > 0.99 && px[2] < 0.01, "override survives save/load: {px:?}");
    // Importing again keeps both copies apart (fresh ids).
    let r2 = t.execute("essential.importTemplate", json!({"path": path, "addToComp": false})).unwrap();
    assert_ne!(r2["comp"], r["comp"]);
    assert!(r2["layer"].is_null());
    // Not a template.
    std::fs::write(dir.join("bad.ectemplate"), b"nope").unwrap();
    assert!(t.execute("essential.importTemplate", json!({"path": dir.join("bad.ectemplate").to_string_lossy()})).is_err());
}

/// `template` with `media` entries (archive name, contents) added, written to `out`.
fn with_media(template: &str, out: &std::path::Path, media: &[(&str, &[u8])]) {
    let mut entries = effectcraft_lottie::zip::read_stored(&std::fs::read(template).unwrap());
    entries.extend(media.iter().map(|(n, d)| (n.to_string(), d.to_vec())));
    std::fs::write(out, effectcraft_lottie::zip::store(&entries)).unwrap();
}

#[test]
fn template_media_extracts_only_a_bare_file_in_an_item_folder() {
    // Hostile entry names (`../`, absolute, drive) are covered by
    // `template_import_writes_media_only_into_its_media_folder`; the shared archive writer
    // refuses to build those fixtures here.
    let dir = out_dir("ectemplate-media-paths");
    let (mut s, card, _, _) = card();
    let good = dir.join("Card.ectemplate").to_string_lossy().to_string();
    s.execute("essential.exportTemplate", json!({"comp": card.0, "path": good})).unwrap();
    let mut t = Session::default();
    t.execute("comp.new", json!({"name": "Show", "width": 64, "height": 64, "frameRate": 30, "duration": 2})).unwrap();
    // A bare file extracts. An extra directory under the item does not.
    let nested = dir.join("Nested.ectemplate");
    with_media(&good, &nested, &[("media/7/clip.png", b"data"), ("media/7/sub/clip.png", b"deep")]);
    t.execute("essential.importTemplate", json!({"path": nested.to_string_lossy()})).unwrap();
    assert_eq!(std::fs::read(dir.join("Nested Media/7/clip.png")).unwrap(), b"data");
    assert!(!dir.join("Nested Media/7/sub/clip.png").exists());
}

#[test]
fn a_failed_media_write_fails_the_import_and_removes_what_it_wrote() {
    let dir = out_dir("ectemplate-media-fail");
    let (mut s, card, _, _) = card();
    let good = dir.join("Card.ectemplate").to_string_lossy().to_string();
    s.execute("essential.exportTemplate", json!({"comp": card.0, "path": good})).unwrap();
    let t1 = dir.join("Broken.ectemplate");
    with_media(&good, &t1, &[("media/0/first.png", b"one"), ("media/1/second.png", b"two")]);
    // `Broken Media/1` is a file, so `1/second.png` can't be written.
    std::fs::create_dir_all(dir.join("Broken Media")).unwrap();
    std::fs::write(dir.join("Broken Media/1"), b"in the way").unwrap();
    let mut t = Session::default();
    let items = t.project.items.len();
    let e = t.execute("essential.importTemplate", json!({"path": t1.to_string_lossy()})).unwrap_err().to_string();
    assert!(e.contains("cannot extract"), "{e}");
    assert!(!dir.join("Broken Media/0/first.png").exists(), "the file this import wrote is removed");
    assert!(!dir.join("Broken Media/0").exists(), "the folder this import made is removed");
    assert_eq!(std::fs::read(dir.join("Broken Media/1")).unwrap(), b"in the way", "what was there stays");
    assert_eq!(t.project.items.len(), items);
}

/// #2121: a media file that was already there and that the import overwrote gets its own
/// contents back when a later entry fails.
#[test]
fn a_failed_media_write_restores_the_files_the_import_overwrote() {
    let dir = out_dir("ectemplate-media-restore");
    let (mut s, card, _, _) = card();
    let good = dir.join("Card.ectemplate").to_string_lossy().to_string();
    s.execute("essential.exportTemplate", json!({"comp": card.0, "path": good})).unwrap();
    let t1 = dir.join("Restore.ectemplate");
    with_media(&good, &t1, &[("media/0/first.png", b"from the template"), ("media/1/second.png", b"two")]);
    std::fs::create_dir_all(dir.join("Restore Media/0")).unwrap();
    std::fs::write(dir.join("Restore Media/0/first.png"), b"already here").unwrap();
    // `Restore Media/1` is a file, so `1/second.png` can't be written.
    std::fs::write(dir.join("Restore Media/1"), b"in the way").unwrap();
    let mut t = Session::default();
    let e = t.execute("essential.importTemplate", json!({"path": t1.to_string_lossy()})).unwrap_err().to_string();
    assert!(e.contains("cannot extract"), "{e}");
    assert_eq!(std::fs::read(dir.join("Restore Media/0/first.png")).unwrap(), b"already here", "the overwritten file is restored");
}

/// #2121: `mediaFiles` counts only the entries an import extracts, so a template whose media
/// entries are all skipped needs no media folder.
#[test]
fn template_info_counts_only_the_media_an_import_extracts() {
    let dir = out_dir("ectemplate-media-count");
    let (mut s, card, _, _) = card();
    let good = dir.join("Card.ectemplate").to_string_lossy().to_string();
    s.execute("essential.exportTemplate", json!({"comp": card.0, "path": good})).unwrap();
    let count = |t: &mut Session, p: &std::path::Path| {
        let info = t.execute("essential.templateInfo", json!({"path": p.to_string_lossy()})).unwrap();
        info["mediaFiles"].as_u64().unwrap()
    };
    let mut t = Session::default();
    let skipped = dir.join("Skipped.ectemplate");
    with_media(&good, &skipped, &[("media/x/clip.png", b"x"), ("media/7/sub/clip.png", b"deep"), ("media/", b"")]);
    let plain = count(&mut t, std::path::Path::new(&good));
    assert_eq!(count(&mut t, &skipped), plain, "entries an import skips are not counted");
    let one = dir.join("One.ectemplate");
    with_media(&skipped.to_string_lossy(), &one, &[("media/7/clip.png", b"data")]);
    assert!(count(&mut t, &one) > plain, "an extractable entry is counted");
}

#[cfg(unix)]
#[test]
fn template_media_is_not_written_through_a_symbolic_link() {
    let dir = out_dir("ectemplate-media-link");
    let (mut s, card, _, _) = card();
    let good = dir.join("Card.ectemplate").to_string_lossy().to_string();
    s.execute("essential.exportTemplate", json!({"comp": card.0, "path": good})).unwrap();
    let elsewhere = dir.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    let t1 = dir.join("Linked.ectemplate");
    with_media(&good, &t1, &[("media/1/clip.png", b"data")]);
    let mut t = Session::default();
    // The media folder itself, then a folder inside it, point elsewhere.
    std::os::unix::fs::symlink(&elsewhere, dir.join("Linked Media")).unwrap();
    let e = t.execute("essential.importTemplate", json!({"path": t1.to_string_lossy()})).unwrap_err().to_string();
    assert!(e.contains("symbolic link"), "{e}");
    std::fs::remove_file(dir.join("Linked Media")).unwrap();
    std::fs::create_dir_all(dir.join("Linked Media")).unwrap();
    std::os::unix::fs::symlink(&elsewhere, dir.join("Linked Media/1")).unwrap();
    let e = t.execute("essential.importTemplate", json!({"path": t1.to_string_lossy()})).unwrap_err().to_string();
    assert!(e.contains("symbolic link"), "{e}");
    assert_eq!(std::fs::read_dir(&elsewhere).unwrap().count(), 0, "nothing was written through the link");
    // A link at a later entry's folder refuses the import before an earlier entry is written.
    let t2 = dir.join("Later.ectemplate");
    with_media(&good, &t2, &[("media/1/first.png", b"one"), ("media/2/second.png", b"two")]);
    std::fs::create_dir_all(dir.join("Later Media")).unwrap();
    std::os::unix::fs::symlink(&elsewhere, dir.join("Later Media/2")).unwrap();
    let e = t.execute("essential.importTemplate", json!({"path": t2.to_string_lossy()})).unwrap_err().to_string();
    assert!(e.contains("symbolic link"), "{e}");
    assert!(!dir.join("Later Media/1").exists(), "nothing was written before the link was found");
    assert_eq!(std::fs::read_dir(&elsewhere).unwrap().count(), 0);
}

/// Entries whose names differ only in case share one file on a case-insensitive file system:
/// the import writes it once, and footage naming either entry points at it. (On a
/// case-sensitive file system both entries are written, and the footage still points into the
/// media folder.)
#[test]
fn template_media_entries_that_differ_only_in_case_all_map_to_the_extracted_file() {
    let dir = out_dir("ectemplate-media-case");
    std::fs::write(dir.join("A.png"), b"source").unwrap();
    let mut s = Session::default();
    let clip = s
        .edit("x", None, |proj, _| {
            let f = effectcraft_project::Footage {
                path: dir.join("A.png").to_string_lossy().into_owned(),
                kind: effectcraft_project::FootageKind::Still,
                width: 16,
                height: 16,
                has_video: true,
                ..Default::default()
            };
            Ok(proj.add_item("A.png", Default::default(), None, effectcraft_project::ItemKind::Footage(f)))
        })
        .unwrap();
    s.execute("comp.new", json!({"name": "Case", "width": 16, "height": 16, "frameRate": 30, "duration": 1})).unwrap();
    let comp = s.active_comp_id().unwrap();
    s.execute("layer.addItem", json!({"item": clip.0})).unwrap();
    let solid = s.execute("layer.newSolid", json!({"color": "#ffffff"})).unwrap()["layer"].as_u64().unwrap();
    s.execute("essential.addProperty", json!({"layer": solid, "path": "transform/opacity"})).unwrap();
    let src = dir.join("Case.ectemplate");
    s.execute("essential.exportTemplate", json!({"comp": comp.0, "path": src.to_string_lossy()})).unwrap();
    // The entry the footage names is `media/<id>/A.png`; another entry differs only in case.
    let aliased = dir.join("Aliased.ectemplate");
    with_media(&src.to_string_lossy(), &aliased, &[(&format!("media/{}/a.png", clip.0), b"later")]);
    let mut t = Session::default();
    t.execute("essential.importTemplate", json!({"path": aliased.to_string_lossy()})).unwrap();
    let media = dir.join("Aliased Media");
    let path = t
        .project
        .items
        .values()
        .find_map(|it| match &it.kind {
            effectcraft_project::ItemKind::Footage(f) => Some(f.path.clone()),
            _ => None,
        })
        .expect("the imported footage");
    assert!(std::path::Path::new(&path).starts_with(&media), "the footage points into the media folder: {path}");
    assert!(std::path::Path::new(&path).is_file(), "{path}");
}

#[test]
fn template_import_checks_the_combined_id_counter() {
    use effectcraft_project::limits::MAX_NEXT_ID;
    let dir = out_dir("ectemplate-counter");
    let (mut s, card, _solid, _ids) = card();
    let path = dir.join("Card.ectemplate").to_string_lossy().to_string();
    s.execute("essential.exportTemplate", json!({"comp": card.0, "path": path})).unwrap();
    // The card has no footage, so add a media entry: an accepted import writes it, which shows
    // that the refusal below comes before the media is written.
    let mut entries = effectcraft_lottie::zip::read_stored(&std::fs::read(&path).unwrap());
    entries.push(("media/4/clip.png".to_string(), b"data".to_vec()));
    std::fs::write(&path, effectcraft_lottie::zip::store(&entries)).unwrap();
    let (_, sub, _) = crate::cmd::essential::read_template(&std::fs::read(&path).unwrap()).unwrap();
    let n = sub.next_id;

    let mut t = Session::default();
    t.execute("comp.new", json!({"name": "Show", "width": 64, "height": 64, "frameRate": 30, "duration": 2})).unwrap();
    let items = t.project.items.len();
    // One over the bound: refused, and the open project is as it was.
    let over = MAX_NEXT_ID - n + 1;
    std::sync::Arc::make_mut(&mut t.project).next_id = over;
    let e = t.execute("essential.importTemplate", json!({"path": path})).unwrap_err();
    assert!(e.to_string().contains("out of range") && e.to_string().contains("open project"), "{e}");
    assert_eq!((t.project.next_id, t.project.items.len()), (over, items));
    assert!(!dir.join("Card Media").exists(), "nothing was written");
    // Exactly at the bound: imported.
    std::sync::Arc::make_mut(&mut t.project).next_id = over - 1;
    t.execute("essential.importTemplate", json!({"path": path})).unwrap();
    assert!(t.project.items.len() > items);
    assert!(dir.join("Card Media").join("4").join("clip.png").is_file(), "the accepted import extracts the media");
}

#[test]
fn template_export_refuses_a_counter_past_the_limit() {
    use effectcraft_project::limits::MAX_NEXT_ID;
    let dir = out_dir("ectemplate-export-counter");
    let (mut s, card, _solid, _ids) = card();
    let path = dir.join("Card.ectemplate").to_string_lossy().to_string();
    let _ = std::fs::remove_file(&path);
    // One below the limit: exported, and it imports into a fresh project (whose counter is 1, so
    // the shifted counter is exactly the limit).
    std::sync::Arc::make_mut(&mut s.project).next_id = MAX_NEXT_ID - 1;
    s.execute("essential.exportTemplate", json!({"comp": card.0, "path": path})).unwrap();
    let mut t = Session::default();
    assert_eq!(t.project.next_id, 1);
    t.execute("essential.importTemplate", json!({"path": path})).unwrap();
    assert_eq!(t.project.next_id, MAX_NEXT_ID);
    std::fs::remove_file(&path).unwrap();
    // At the limit no project could import it, and past it the file would not open: refused,
    // and nothing is written.
    for next_id in [MAX_NEXT_ID, MAX_NEXT_ID + 1] {
        std::sync::Arc::make_mut(&mut s.project).next_id = next_id;
        let e = s.execute("essential.exportTemplate", json!({"path": path, "comp": card.0})).unwrap_err();
        assert!(e.to_string().contains("can't be exported"), "{e}");
        assert!(!std::path::Path::new(&path).exists());
    }
}

#[test]
fn template_import_refuses_a_manifest_comp_that_would_overflow_before_writing_media() {
    let dir = out_dir("ectemplate-comp-overflow");
    let (mut s, card, _solid, _ids) = card();
    let path = dir.join("Card.ectemplate").to_string_lossy().to_string();
    s.execute("essential.exportTemplate", json!({"comp": card.0, "path": path})).unwrap();
    let mut entries = effectcraft_lottie::zip::read_stored(&std::fs::read(&path).unwrap());
    for (k, v) in &mut entries {
        if k == "manifest.json" {
            let mut m: serde_json::Value = serde_json::from_slice(v).unwrap();
            m["comp"] = json!(u64::MAX);
            *v = serde_json::to_vec(&m).unwrap();
        }
    }
    entries.push(("media/4/clip.png".to_string(), b"data".to_vec()));
    std::fs::write(&path, effectcraft_lottie::zip::store(&entries)).unwrap();
    let mut t = Session::default();
    t.execute("comp.new", json!({"name": "Show", "width": 64, "height": 64, "frameRate": 30, "duration": 2})).unwrap();
    let (next_id, items) = (t.project.next_id, t.project.items.len());
    let e = t.execute("essential.importTemplate", json!({"path": path})).unwrap_err();
    assert!(e.to_string().contains("out of range"), "{e}");
    assert_eq!((t.project.next_id, t.project.items.len()), (next_id, items));
    assert!(!dir.join("Card Media").exists(), "nothing was written");
}

#[test]
fn template_import_writes_media_only_into_its_media_folder() {
    let root = out_dir("ectemplate-names");
    let dir = root.join("a").join("b");
    std::fs::create_dir_all(&dir).unwrap();
    let (mut s, card, _solid, _ids) = card();
    let src = dir.join("Src.ectemplate");
    s.execute("essential.exportTemplate", json!({"comp": card.0, "path": src.to_string_lossy()})).unwrap();
    let mut entries = effectcraft_lottie::zip::read_stored(&std::fs::read(&src).unwrap());
    std::fs::remove_file(&src).unwrap();
    let abs = root.join("abs").join("x").to_string_lossy().replace('\\', "/");
    let mut names = Vec::new();
    for name in [
        "../x",
        "media/../../x",
        "media/1/../../../x",
        &format!("media/{abs}"),
        &format!("media/6{abs}"),
        "media/C:\\x",
        "media/7/C:\\x",
        "media/x/clip.png",
        "media/8/sub/clip.png",
        "media/2/..",
        "media/3/",
        "media/4/clip.png",
        "media/5/clip.png",
    ] {
        // The shared writer refuses unsafe names. Build a valid archive, then
        // change only the fixture's two filename fields without moving payloads.
        let placeholder = format!("#{:0>width$}#", names.len(), width = name.len() - 2);
        names.push((placeholder.clone(), name.to_string()));
        entries.push((placeholder, b"data".to_vec()));
    }
    let path = dir.join("T.ectemplate");
    let mut archive = effectcraft_lottie::zip::try_store(&entries).unwrap();
    for (placeholder, name) in names {
        let offsets: Vec<_> = archive.windows(placeholder.len()).enumerate().filter_map(|(i, w)| (w == placeholder.as_bytes()).then_some(i)).collect();
        assert_eq!(offsets.len(), 2);
        for offset in offsets {
            archive[offset..offset + name.len()].copy_from_slice(name.as_bytes());
        }
    }
    std::fs::write(&path, archive).unwrap();
    s.execute("essential.importTemplate", json!({"path": path.to_string_lossy()})).unwrap();

    let media = dir.join("T Media");
    fn files(d: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        for e in std::fs::read_dir(d).unwrap().map(|e| e.unwrap().path()) {
            if e.is_dir() { files(&e, out) } else { out.push(e) }
        }
    }
    let mut found = vec![];
    files(&root, &mut found);
    let in_item = |f: &std::path::Path| f.parent().and_then(std::path::Path::parent) == Some(media.as_path());
    for f in &found {
        assert!(f == &path || in_item(f), "written outside an item folder of the media folder: {f:?}");
    }
    let mut names: Vec<String> = found.iter().filter(|f| in_item(f)).map(|f| f.strip_prefix(&media).unwrap().to_string_lossy().replace('\\', "/")).collect();
    names.sort();
    assert_eq!(names, ["4/clip.png", "5/clip.png"]);
}

#[test]
fn media_replacement_swaps_footage_per_instance() {
    use std::sync::Arc;
    // Two "footage" items rendered by a fake source: item → solid colour.
    struct Colors;
    impl crate::render::FootageSource for Colors {
        fn frame(&self, _: ItemId, f: &effectcraft_project::Footage, _: Tick) -> Option<Arc<effectcraft_raster::Image>> {
            let c = if f.path.contains("red") { [1.0, 0.0, 0.0, 1.0] } else { [0.0, 0.0, 1.0, 1.0] };
            Some(Arc::new(effectcraft_raster::Image::filled(16, 16, c)))
        }
    }
    let mut s = Session { footage: Arc::new(Colors), ..Default::default() };
    let foot = |p: &str| effectcraft_project::Footage {
        path: p.into(),
        kind: effectcraft_project::FootageKind::Still,
        width: 16,
        height: 16,
        has_video: true,
        ..Default::default()
    };
    let (red, blue) = s
        .edit("x", None, |proj, _| {
            let r = proj.add_item("red.png", Default::default(), None, effectcraft_project::ItemKind::Footage(foot("red.png")));
            let b = proj.add_item("blue.png", Default::default(), None, effectcraft_project::ItemKind::Footage(foot("blue.png")));
            Ok((r, b))
        })
        .unwrap();
    s.execute("comp.new", json!({"name": "Slot", "width": 16, "height": 16, "frameRate": 30, "duration": 1})).unwrap();
    let slot = s.active_comp_id().unwrap();
    let fl = s.execute("layer.addItem", json!({"item": red.0})).unwrap()["layer"].as_u64().unwrap();
    let m = s.execute("essential.addMedia", json!({"layer": fl})).unwrap()["control"].as_u64().unwrap();
    s.execute("comp.new", json!({"name": "Main", "width": 16, "height": 16, "frameRate": 30, "duration": 1})).unwrap();
    let main = s.active_comp_id().unwrap();
    let inst = s.execute("layer.addItem", json!({"item": slot.0})).unwrap()["layer"].as_u64().unwrap();
    assert!(center(&s, main)[0] > 0.99);
    s.execute("essential.set", json!({"layer": inst, "control": m, "item": blue.0})).unwrap();
    let px = center(&s, main);
    assert!(px[2] > 0.99 && px[0] < 0.01, "{px:?}");
    assert!(center(&s, slot)[0] > 0.99, "the source keeps its media");
    assert_eq!(s.execute("essential.instance", json!({"layer": inst})).unwrap()["controls"][0]["type"], "media");
    s.execute("essential.revert", json!({"layer": inst})).unwrap();
    assert!(center(&s, main)[0] > 0.99);
}

/// `item` is for Media Replacement controls: on any other control it is refused, also beside a
/// `value`, and the instance keeps its values.
#[test]
fn an_item_is_refused_for_a_control_that_is_not_media() {
    let (mut s, card, _, ids) = card();
    let photo = s.execute("file.importPlaceholder", json!({})).unwrap()["item"].clone();
    s.execute("comp.new", json!({"name": "Main", "width": 64, "height": 64, "frameRate": 30, "duration": 2})).unwrap();
    let inst = s.execute("layer.addItem", json!({"item": card.0})).unwrap()["layer"].as_u64().unwrap();
    let before = s.execute("essential.instance", json!({"layer": inst})).unwrap();
    for (control, value) in [("color", json!("#00ff00")), ("opacity", json!(50)), ("title", json!("Anna Smith"))] {
        for value in [Value::Null, value] {
            let r = s.execute("essential.set", json!({"layer": inst, "control": ids[control], "item": photo, "value": value}));
            assert!(r.is_err(), "{control} {value}: {r:?}");
            assert_eq!(s.execute("essential.instance", json!({"layer": inst})).unwrap(), before, "{control} {value}");
        }
    }
}

/// A Media Replacement control takes footage with a picture and nothing else, whether it is given
/// as `item` or as the `value` that `essential.instance` answers for it.
#[test]
fn a_media_control_takes_only_footage_with_a_picture() {
    let mut s = Session::default();
    let foot = |s: &mut Session| s.execute("file.importPlaceholder", json!({})).unwrap()["item"].clone();
    let (default, replacement) = (foot(&mut s), foot(&mut s));
    s.execute("comp.new", json!({"name": "Slot", "width": 16, "height": 16, "frameRate": 30, "duration": 1})).unwrap();
    let slot = s.active_comp_id().unwrap();
    let clip = s.execute("layer.addItem", json!({"item": default})).unwrap()["layer"].as_u64().unwrap();
    let media = s.execute("essential.addMedia", json!({"layer": clip})).unwrap()["control"].as_u64().unwrap();
    s.execute("comp.new", json!({"name": "Main", "width": 16, "height": 16, "frameRate": 30, "duration": 1})).unwrap();
    let inst = s.execute("layer.addItem", json!({"item": slot.0})).unwrap()["layer"].as_u64().unwrap();
    let shown = |s: &mut Session| s.execute("essential.instance", json!({"layer": inst})).unwrap()["controls"][0].clone();
    let before = shown(&mut s);
    for key in ["item", "value"] {
        // An id no item has, a composition, and what other controls take.
        for wrong in [json!(9999), json!(slot.0), json!("Anna Smith"), json!([1, 0, 0, 1])] {
            let r = s.execute("essential.set", json!({"layer": inst, "control": media, key: wrong}));
            assert!(r.is_err(), "{key} {wrong}: {r:?}");
            assert_eq!(shown(&mut s), before, "{key} {wrong}");
        }
        let answer = s.execute("essential.set", json!({"layer": inst, "control": media, key: replacement})).unwrap();
        // A `value` is answered as on any other control.
        assert_eq!(if key == "item" { &answer["item"] } else { &answer }.as_f64(), replacement.as_f64(), "{key}: {answer}");
        let replaced = shown(&mut s);
        assert_eq!((replaced["value"].as_f64(), &replaced["overridden"]), (replacement.as_f64(), &json!(true)), "{key}");
        // What the instance answers can be given back.
        s.execute("essential.set", json!({"layer": inst, "control": media, "value": replaced["value"]})).unwrap();
        assert_eq!(shown(&mut s), replaced, "{key}");
        s.execute("essential.revert", json!({"layer": inst})).unwrap();
        assert_eq!(shown(&mut s), before, "{key}: reverted");
        // Edits with the same merge key are one step to undo, as on any other control.
        for item in [&replacement, &default] {
            s.execute("essential.set", json!({"layer": inst, "control": media, key: item, "merge": "swap"})).unwrap();
        }
        s.execute("edit.undo", json!({})).unwrap();
        assert_eq!(shown(&mut s), before, "{key}: undone in one step");
    }
}

/// #4129: media only an instance's override names is in use, so cleaning the project keeps it.
#[test]
fn cleaning_the_project_keeps_replacement_media() {
    for command in ["file.reduceProject", "file.removeUnusedFootage"] {
        let mut s = Session::default();
        let foot = |s: &mut Session| ItemId(s.execute("file.importPlaceholder", json!({})).unwrap()["item"].as_u64().unwrap());
        let (default, replacement, unused) = (foot(&mut s), foot(&mut s), foot(&mut s));
        s.execute("comp.new", json!({"name": "Slot", "width": 16, "height": 16, "frameRate": 30, "duration": 1})).unwrap();
        let slot = s.active_comp_id().unwrap();
        let clip = s.execute("layer.addItem", json!({"item": default.0})).unwrap()["layer"].as_u64().unwrap();
        let media = s.execute("essential.addMedia", json!({"layer": clip})).unwrap()["control"].as_u64().unwrap();
        s.execute("comp.new", json!({"name": "Main", "width": 16, "height": 16, "frameRate": 30, "duration": 1})).unwrap();
        let main = s.active_comp_id().unwrap();
        let instance = s.execute("layer.addItem", json!({"item": slot.0})).unwrap()["layer"].as_u64().unwrap();
        s.execute("essential.set", json!({"layer": instance, "control": media, "item": replacement.0})).unwrap();
        s.state.project_selection = vec![main];
        s.execute(command, json!({})).unwrap();
        for (what, item, kept) in [("default", default, true), ("replacement", replacement, true), ("unused", unused, false)] {
            assert_eq!(s.project.item(item).is_some(), kept, "{command}: {what}");
        }
        // Reverted, nothing uses the replacement any more.
        s.execute("essential.revert", json!({"layer": instance})).unwrap();
        s.state.project_selection = vec![main];
        s.execute(command, json!({})).unwrap();
        assert!(s.project.item(replacement).is_none(), "{command}: reverted");
        assert!(s.project.item(default).is_some(), "{command}: default");
    }
}

/// #1747: a collapsed precomp with an Essential Property override must keep drawing its nested
/// layers past the precomp's frame instead of falling back to a flattened, clipped frame.
#[test]
fn collapsed_precomp_applies_property_overrides_without_clipping() {
    struct AddY;
    impl effectcraft_render::ExprHost for AddY {
        fn eval(
            &self,
            _: &effectcraft_render::EvalCtx,
            _: &effectcraft_project::Layer,
            _: &effectcraft_project::Property,
            value: &effectcraft_keyframe::Value,
        ) -> Result<effectcraft_keyframe::Value, String> {
            Ok(match value {
                effectcraft_keyframe::Value::Vec3([x, y, z]) => effectcraft_keyframe::Value::Vec3([*x, y + 100.0, *z]),
                _ => value.clone(),
            })
        }
    }
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Inner", "width": 400, "height": 300, "frameRate": 30, "duration": 2})).unwrap();
    let inner = s.active_comp_id().unwrap();
    let box_ = s.execute("layer.newSolid", json!({"name": "Box", "color": "#ffffff", "width": 100, "height": 100})).unwrap()["layer"].as_u64().unwrap();
    s.execute("prop.set", json!({"layer": box_, "path": "transform/position", "value": [200, 50, 0]})).unwrap();
    // The source property's expression still runs after the instance override.
    s.execute("prop.setExpression", json!({"layer": box_, "path": "transform/position", "expression": "value + [0, 100, 0]"})).unwrap();
    let position = s.execute("essential.addProperty", json!({"layer": box_, "path": "transform/position"})).unwrap()["controls"][0].as_u64().unwrap();
    s.execute("comp.new", json!({"name": "Outer", "width": 400, "height": 600, "frameRate": 30, "duration": 2})).unwrap();
    let outer = s.active_comp_id().unwrap();
    let instance = s.execute("layer.addItem", json!({"item": inner.0})).unwrap()["layer"].as_u64().unwrap();
    let other = s.execute("layer.addItem", json!({"item": inner.0})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.setSwitch", json!({"layers": [instance, other], "switch": "collapse", "value": true})).unwrap();
    s.expr = Some(std::sync::Arc::new(AddY));
    s.execute("layer.select", json!({"layers": [instance]})).unwrap();
    s.execute("essential.set", json!({"layer": instance, "control": position, "value": [200, -120, 0]})).unwrap();
    s.execute("layer.select", json!({"layers": [other]})).unwrap();
    s.execute("essential.set", json!({"layer": other, "control": position, "value": [200, 220, 0]})).unwrap();
    let img = s.render(outer, Tick::ZERO, RenderOpts::default());
    // The expression adds 100 px: the overrides give inner y = -20 and 320. The first maps to
    // outer y = 130 (the precomp is centred at 300) and its 100 px box spans 80..179, 70 px above
    // the instance's frame (150..449), where a flattened precomp would stop. The second maps to
    // 470 and spans 420..519, past the bottom.
    assert!(img.get(200, 100)[3] > 0.99, "the override draws above the nested frame: {:?}", img.get(200, 100));
    assert!(img.get(200, 90)[3] > 0.99, "the box reaches the top of its overridden bounds");
    assert!(img.get(200, 500)[3] > 0.99, "the other instance keeps its own override: {:?}", img.get(200, 500));
    assert!(img.get(200, 200)[3] < 0.01, "nothing is left between the instances");
}

/// #1747: two collapsed instances of the same comp keep their own source-affecting property
/// overrides in the layer cache (the nested layers' ids and static values are identical).
#[test]
fn collapsed_instances_keep_distinct_property_overrides_in_the_cache() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Card", "width": 64, "height": 64, "frameRate": 30, "duration": 2})).unwrap();
    let card = s.active_comp_id().unwrap();
    let solid = s.execute("layer.newSolid", json!({"name": "BG", "color": "#ffffff", "width": 64, "height": 64})).unwrap()["layer"].as_u64().unwrap();
    s.execute("effect.apply", json!({"layer": solid, "effect": "Fill"})).unwrap();
    let color = s.execute("essential.addProperty", json!({"layer": solid, "path": "effects/#1/color"})).unwrap()["controls"][0].as_u64().unwrap();
    s.execute("comp.new", json!({"name": "Main", "width": 200, "height": 100, "frameRate": 30, "duration": 2})).unwrap();
    let main = s.active_comp_id().unwrap();
    let a = s.execute("layer.addItem", json!({"item": card.0})).unwrap()["layer"].as_u64().unwrap();
    let b = s.execute("layer.addItem", json!({"item": card.0})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.setSwitch", json!({"layers": [a, b], "switch": "collapse", "value": true})).unwrap();
    s.execute("prop.set", json!({"layer": a, "path": "transform/position", "value": [60, 50, 0]})).unwrap();
    s.execute("prop.set", json!({"layer": b, "path": "transform/position", "value": [140, 50, 0]})).unwrap();
    s.execute("layer.select", json!({"layers": [a]})).unwrap();
    s.execute("essential.set", json!({"layer": a, "control": color, "value": [1.0, 0.0, 0.0, 1.0]})).unwrap();
    s.execute("layer.select", json!({"layers": [b]})).unwrap();
    s.execute("essential.set", json!({"layer": b, "control": color, "value": [0.0, 0.0, 1.0, 1.0]})).unwrap();
    let img = s.render(main, Tick::ZERO, RenderOpts::default());
    let left = img.get(60, 50);
    let right = img.get(140, 50);
    assert!(left[0] > 0.99 && left[2] < 0.01, "left instance is red: {left:?}");
    assert!(right[2] > 0.99 && right[0] < 0.01, "right instance is blue: {right:?}");
}

/// #1747 with Media Replacement: the replacement footage and the position override both apply
/// while the precomp stays collapsed, so the box is blue and still draws above the frame.
#[test]
fn collapsed_precomp_applies_media_replacement_without_clipping() {
    struct Colors;
    impl crate::render::FootageSource for Colors {
        fn frame(&self, _: ItemId, f: &effectcraft_project::Footage, _: Tick) -> Option<std::sync::Arc<effectcraft_raster::Image>> {
            let c = if f.path.contains("blue") { [0.0, 0.0, 1.0, 1.0] } else { [1.0, 0.0, 0.0, 1.0] };
            Some(std::sync::Arc::new(effectcraft_raster::Image::filled(100, 100, c)))
        }
    }
    let mut s = Session { footage: std::sync::Arc::new(Colors), ..Default::default() };
    let footage = |path: &str| effectcraft_project::Footage {
        path: path.into(),
        kind: effectcraft_project::FootageKind::Still,
        width: 100,
        height: 100,
        has_video: true,
        ..Default::default()
    };
    let (red, blue) = s
        .edit("test", None, |proj, _| {
            let red = proj.add_item("red.png", Default::default(), None, effectcraft_project::ItemKind::Footage(footage("red.png")));
            let blue = proj.add_item("blue.png", Default::default(), None, effectcraft_project::ItemKind::Footage(footage("blue.png")));
            Ok((red, blue))
        })
        .unwrap();
    s.execute("comp.new", json!({"name": "Inner", "width": 400, "height": 300, "frameRate": 30, "duration": 2})).unwrap();
    let inner = s.active_comp_id().unwrap();
    let clip = s.execute("layer.addItem", json!({"item": red.0})).unwrap()["layer"].as_u64().unwrap();
    s.execute("prop.set", json!({"layer": clip, "path": "transform/position", "value": [200, 50, 0]})).unwrap();
    let media = s.execute("essential.addMedia", json!({"layer": clip})).unwrap()["control"].as_u64().unwrap();
    let position = s.execute("essential.addProperty", json!({"layer": clip, "path": "transform/position"})).unwrap()["controls"][0].as_u64().unwrap();
    s.execute("comp.new", json!({"name": "Outer", "width": 400, "height": 600, "frameRate": 30, "duration": 2})).unwrap();
    let outer = s.active_comp_id().unwrap();
    let instance = s.execute("layer.addItem", json!({"item": inner.0})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.setSwitch", json!({"layers": [instance], "switch": "collapse", "value": true})).unwrap();
    s.execute("layer.select", json!({"layers": [instance]})).unwrap();
    s.execute("essential.set", json!({"layer": instance, "control": position, "value": [200, -20, 0]})).unwrap();
    s.execute("essential.set", json!({"layer": instance, "control": media, "item": blue.0})).unwrap();
    let img = s.render(outer, Tick::ZERO, RenderOpts::default());
    let above = img.get(200, 100);
    assert!(above[2] > 0.99 && above[0] < 0.01, "the replacement media is blue above the frame: {above:?}");
    assert!(img.get(200, 200)[3] < 0.01, "the collapsed box is not clipped at the nested frame");
}

/// Responsive Design — Time: stretching a precomp keeps its protected regions at their
/// original speed; the unprotected parts absorb the stretch.
#[test]
fn protected_regions_keep_speed_under_time_stretch() {
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Inner", "width": 32, "height": 32, "frameRate": 30, "duration": 4})).unwrap();
    let inner = s.active_comp_id().unwrap();
    // Intro 0–1 s and outro 3–4 s.
    s.execute("time.set", json!({"time": 1.0})).unwrap();
    s.execute("comp.responsiveTime", json!({"op": "intro"})).unwrap();
    s.execute("time.set", json!({"time": 3.0})).unwrap();
    s.execute("comp.responsiveTime", json!({"op": "outro"})).unwrap();
    let comp = s.project.comp(inner).unwrap().clone();
    assert_eq!(crate::render::eval::protected_regions(&comp), vec![(0.0, 1.0), (3.0, 4.0)]);
    s.execute("comp.new", json!({"name": "Outer", "width": 32, "height": 32, "frameRate": 30, "duration": 10})).unwrap();
    let outer = s.active_comp_id().unwrap();
    let l = s.execute("layer.addItem", json!({"item": inner.0})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.select", json!({"layers": [l]})).unwrap();
    s.execute("layer.timeStretch", json!({"percent": 200})).unwrap();
    let st = |s: &Session, t: f64| {
        let c = s.project.comp(outer).unwrap();
        let layer = c.layer(LayerId(l)).unwrap();
        crate::render::EvalCtx::new(&s.project, outer, c, Tick::from_seconds_f64(t)).source_time(layer).seconds()
    };
    // 8 s total: intro 1 s at speed 1, middle 2 s stretched to 6 s, outro 1 s at speed 1.
    let near = |a: f64, b: f64| (a - b).abs() < 1e-6;
    assert!(near(st(&s, 0.5), 0.5));
    assert!(near(st(&s, 1.0), 1.0));
    assert!(near(st(&s, 4.0), 2.0));
    assert!(near(st(&s, 7.0), 3.0));
    assert!(near(st(&s, 7.5), 3.5), "outro plays at full speed: {}", st(&s, 7.5));
    // Protected regions play at the original speed: one comp second = one source second.
    assert!(near(st(&s, 0.8) - st(&s, 0.3), 0.5));
    assert!(near(st(&s, 7.9) - st(&s, 7.4), 0.5));
    assert!(near(st(&s, 5.0) - st(&s, 4.0), 1.0 / 3.0), "the middle is slowed down 3×");
    // Compressing to 75 %: the middle plays faster.
    s.execute("layer.timeStretch", json!({"percent": 75})).unwrap();
    assert!(near(st(&s, 0.5), 0.5));
    assert!(near(st(&s, 1.0 + 0.5), 1.0 + 0.5 / 0.5), "{}", st(&s, 1.5));
    // Without protected regions the plain stretch applies.
    s.execute("comp.open", json!({"comp": inner.0})).ok();
    let mut p = (*s.project).clone();
    p.comp_mut(inner).unwrap().markers.clear();
    s.project = std::sync::Arc::new(p);
    assert!(near(st(&s, 1.5), 2.0));
}

/// A project with one template instance on "Main": (session, Main, the instance's layer id,
/// the card's control ids, the instance's identity).
fn with_instance() -> (Session, ItemId, u64, Value, u64) {
    let (mut s, card, _, ids) = card();
    // The tests below count undo steps: none may fall off the end.
    s.prefs.general.undo_levels = 500;
    s.execute("comp.new", json!({"name": "Main", "width": 64, "height": 64, "frameRate": 30, "duration": 2})).unwrap();
    let main = s.active_comp_id().unwrap();
    let r = s.execute("layer.addItem", json!({"item": card.0})).unwrap();
    let instance = r["instance"].as_u64().expect("layer.addItem answers the identity of a template instance");
    (s, main, r["layer"].as_u64().unwrap(), ids, instance)
}

fn overridden(s: &mut Session, params: Value) -> bool {
    s.execute("essential.instance", params).unwrap()["controls"][1]["overridden"].as_bool().unwrap()
}

/// A call naming an instance that has gone is refused with `InstanceGone` and changes nothing.
fn assert_gone(s: &mut Session, instance: u64, ids: &Value) {
    let revision = s.revision;
    let e = s.execute("essential.set", json!({"instance": instance, "control": ids["opacity"], "value": 10})).unwrap_err();
    assert!(matches!(&e, crate::EngineError::InstanceGone(n) if *n == instance.to_string()), "{e:?}");
    assert_eq!(s.revision, revision, "a refused call changes nothing");
}

#[test]
fn an_instance_identity_follows_undo_redo_and_history_jumps() {
    let (mut s, main, layer, ids, old) = with_instance();
    let card = s.project.find_by_name("Card").unwrap().id.0;
    let base = s.history.undo.len();
    let first = s.history_tree().into_iter().find(|n| n.current).unwrap().id;
    // The identity is answered by every way to find the instance, and is its own, not the ids'.
    let info = s.execute("comp.info", json!({"comp": main.0})).unwrap();
    assert_eq!(info["layers"][0]["instance"], json!(old));
    assert_eq!(s.execute("essential.instance", json!({"layer": layer})).unwrap()["instance"], json!(old));
    // It addresses the instance without `comp`, `layer` or a selection; `layer` alone still works.
    s.execute("essential.set", json!({"instance": old, "control": ids["opacity"], "value": 40})).unwrap();
    assert!(overridden(&mut s, json!({"instance": old})));
    s.execute("essential.revert", json!({"comp": main.0, "layer": layer})).unwrap();
    assert!(!overridden(&mut s, json!({"instance": old})));
    // Undo past its creation: gone. Redo: it is the same instance again.
    let top = s.history.undo.len();
    while s.history.undo.len() >= base {
        s.execute("edit.undo", json!({})).unwrap();
    }
    assert!(s.project.comp(main).unwrap().layer(LayerId(layer)).is_none());
    assert_gone(&mut s, old, &ids);
    while s.history.undo.len() < top {
        s.execute("edit.redo", json!({})).unwrap();
    }
    s.execute("essential.set", json!({"instance": old, "control": ids["opacity"], "value": 40})).unwrap();
    // Undo, then a new instance at the same ids: it is another instance with another identity.
    while s.history.undo.len() >= base {
        s.execute("edit.undo", json!({})).unwrap();
    }
    let again = s.execute("layer.addItem", json!({"comp": main.0, "item": card})).unwrap();
    assert_eq!(again["layer"], json!(layer), "the undo handed the layer id out again");
    let new = again["instance"].as_u64().unwrap();
    assert_ne!(new, old);
    assert_gone(&mut s, old, &ids);
    s.execute("essential.set", json!({"instance": new, "control": ids["opacity"], "value": 40})).unwrap();
    // A jump to the branch that holds the first instance brings its identity back, and takes the
    // second one away.
    assert!(s.goto_history(&first));
    s.execute("essential.set", json!({"instance": old, "control": ids["opacity"], "value": 40})).unwrap();
    assert_gone(&mut s, new, &ids);
    // An identity and a layer that name different layers are a mistake, not a choice.
    let other = s.execute("layer.addItem", json!({"comp": main.0, "item": card})).unwrap()["layer"].clone();
    let e = s.execute("essential.set", json!({"comp": main.0, "instance": old, "layer": other, "control": ids["opacity"], "value": 10})).unwrap_err();
    assert!(e.to_string().contains("different layers"), "{e}");
}

#[test]
fn an_instance_identity_is_refused_after_the_project_is_replaced() {
    let dir = out_dir("essential_instance_identity");
    let path = dir.join("p.ecproj").to_string_lossy().to_string();
    for replacing in ["file.newProject", "file.openDemoProject", "file.closeProject", "file.open", "file.revert"] {
        let (mut s, main, layer, ids, old) = with_instance();
        s.execute("file.saveAs", json!({"path": path})).unwrap();
        s.execute(replacing, if replacing == "file.open" { json!({"path": path}) } else { json!({}) }).unwrap();
        assert_gone(&mut s, old, &ids);
        if replacing == "file.open" || replacing == "file.revert" {
            // The reopened project holds an instance at the very ids of the old one: `comp` and
            // `layer` still reach it, and it has an identity of its own.
            let now = s.execute("essential.instance", json!({"comp": main.0, "layer": layer})).unwrap()["instance"].as_u64().unwrap();
            assert_ne!(now, old);
            s.execute("essential.set", json!({"instance": now, "control": ids["opacity"], "value": 40})).unwrap();
            assert!(overridden(&mut s, json!({"instance": now})));
        }
    }
}

/// A project value passed to `replace_project` may be a clone of one in use and carry identities;
/// those are dropped, so a caller that holds one is refused.
#[test]
fn an_instance_identity_is_refused_after_replacing_with_a_clone_of_the_project() {
    let (mut s, main, layer, ids, old) = with_instance();
    let clone = (*s.project).clone();
    assert_eq!(clone.instance_ids.get(main, LayerId(layer)), Some(old), "the clone carries the identity");
    s.replace_project(clone, None);
    assert_gone(&mut s, old, &ids);
    let now = s.execute("essential.instance", json!({"comp": main.0, "layer": layer})).unwrap()["instance"].as_u64().unwrap();
    assert_ne!(now, old);
}

/// #5066: a duplicated comp's Essential Graphics controls (properties, their links, media and
/// controls inside groups) name the copy's own layers and property uids, keep their ids, and
/// drive instances of the copy without touching the original or its instances.
#[test]
fn duplicating_a_comp_remaps_its_essential_graphics() {
    let mut s = Session::default();
    let clip = s
        .edit("x", None, |proj, _| {
            let f = effectcraft_project::Footage {
                path: "clip.png".into(),
                kind: effectcraft_project::FootageKind::Still,
                width: 16,
                height: 16,
                has_video: true,
                ..Default::default()
            };
            Ok(proj.add_item("clip.png", Default::default(), None, effectcraft_project::ItemKind::Footage(f)))
        })
        .unwrap();
    s.execute("comp.new", json!({"name": "Inner", "width": 16, "height": 16, "frameRate": 30, "duration": 1})).unwrap();
    let inner = s.active_comp_id().unwrap();
    let foot = s.execute("layer.addItem", json!({"item": clip.0})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.setSwitch", json!({"layer": foot, "switch": "video", "value": false})).unwrap();
    let a = s.execute("layer.newSolid", json!({"name": "A", "color": "#ffffff"})).unwrap()["layer"].as_u64().unwrap();
    let b = s.execute("layer.newSolid", json!({"name": "B", "color": "#ffffff"})).unwrap()["layer"].as_u64().unwrap();
    let fade = s.execute("essential.addProperty", json!({"layer": a, "path": "transform/opacity", "name": "Fade"})).unwrap()["controls"][0].as_u64().unwrap();
    s.execute("essential.linkProperty", json!({"control": fade, "layer": b, "path": "transform/opacity"})).unwrap();
    let g = s.execute("essential.addGroup", json!({"name": "More"})).unwrap()["control"].as_u64().unwrap();
    let spin = s.execute("essential.addProperty", json!({"layer": a, "path": "transform/rotation", "group": g})).unwrap()["controls"][0].as_u64().unwrap();
    let mirror = s.execute("essential.addMirror", json!({"control": fade, "group": g})).unwrap()["control"].as_u64().unwrap();
    let media = s.execute("essential.addMedia", json!({"layer": foot, "group": g})).unwrap()["control"].as_u64().unwrap();
    let original_eg = s.project.comp(inner).unwrap().essential.clone().unwrap();
    let original_list = s.execute("essential.list", json!({"comp": inner.0})).unwrap();

    let copy = ItemId(s.execute("project.duplicate", json!({"items": [inner.0]})).unwrap()["items"][0].as_u64().unwrap());
    // The original keeps its controls exactly.
    assert_eq!(s.project.comp(inner).unwrap().essential.as_ref(), Some(&original_eg));
    assert_eq!(s.execute("essential.list", json!({"comp": inner.0})).unwrap(), original_list);

    let l = s.execute("essential.list", json!({"comp": copy.0})).unwrap();
    let ctl = |l: &Value, i: usize| l["controls"][i].clone();
    let more = |l: &Value, i: usize| l["controls"][1]["children"][i].clone();
    assert_eq!((ctl(&l, 0)["id"].as_u64(), ctl(&l, 0)["missing"].as_bool()), (Some(fade), Some(false)));
    assert_eq!((ctl(&l, 0)["path"].as_str(), ctl(&l, 0)["value"].as_f64()), (Some("transform/opacity"), Some(100.0)));
    assert_eq!(ctl(&l, 0)["links"][0]["layerName"], "B");
    assert_eq!((more(&l, 0)["id"].as_u64(), more(&l, 0)["missing"].as_bool()), (Some(spin), Some(false)));
    assert_eq!((more(&l, 1)["id"].as_u64(), more(&l, 1)["missing"].as_bool()), (Some(mirror), Some(false)));
    assert_eq!((more(&l, 2)["id"].as_u64(), more(&l, 2)["item"].as_u64()), (Some(media), Some(clip.0)));

    // An instance of the copy shows the controls with values; setting one changes only it.
    s.execute("comp.new", json!({"name": "Host", "width": 16, "height": 16, "frameRate": 30, "duration": 1})).unwrap();
    let host = s.active_comp_id().unwrap();
    let ci = s.execute("layer.addItem", json!({"item": copy.0})).unwrap()["layer"].as_u64().unwrap();
    s.execute("comp.new", json!({"name": "Host 0", "width": 16, "height": 16, "frameRate": 30, "duration": 1})).unwrap();
    let host0 = s.active_comp_id().unwrap();
    let oi = s.execute("layer.addItem", json!({"item": inner.0})).unwrap()["layer"].as_u64().unwrap();
    let inst = s.execute("essential.instance", json!({"comp": host.0, "layer": ci})).unwrap();
    let find = |inst: &Value, id: u64| inst["controls"].as_array().unwrap().iter().find(|c| c["control"] == id).unwrap().clone();
    assert_eq!(find(&inst, fade)["value"], json!(100.0));
    assert_eq!(find(&inst, spin)["value"], json!(0.0));
    s.execute("essential.set", json!({"comp": host.0, "layer": ci, "control": "Fade", "value": 25})).unwrap();
    let inst = s.execute("essential.instance", json!({"comp": host.0, "layer": ci})).unwrap();
    assert_eq!((find(&inst, fade)["value"].clone(), find(&inst, fade)["overridden"].clone()), (json!(25.0), json!(true)));
    assert_eq!(find(&inst, mirror)["value"], json!(25.0));
    // Both linked solids render at 25 %.
    let px = center(&s, host);
    assert!((px[3] - (1.0 - 0.75 * 0.75)).abs() < 0.02, "copy instance: {px:?}");
    // The original, its instance and the copy's source comp are untouched.
    assert!((center(&s, host0)[3] - 1.0).abs() < 1e-3);
    let oinst = s.execute("essential.instance", json!({"comp": host0.0, "layer": oi})).unwrap();
    assert_eq!((find(&oinst, fade)["value"].clone(), find(&oinst, fade)["overridden"].clone()), (json!(100.0), json!(false)));
    assert_eq!(s.project.comp(inner).unwrap().essential.as_ref(), Some(&original_eg));
    let opa = |s: &Session, c: ItemId, l: LayerId| s.project.comp(c).unwrap().layer(l).unwrap().props.prop("transform/opacity").unwrap().value.as_f64();
    assert_eq!(opa(&s, inner, LayerId(a)), 100.0);
    let copy_a = LayerId(l["controls"][0]["layer"].as_u64().unwrap());
    assert_eq!(opa(&s, copy, copy_a), 100.0);
}

/// #5066: an instance inside a duplicated comp keeps its overrides; they name its renumbered
/// master properties.
#[test]
fn duplicating_a_comp_keeps_its_instances_overrides() {
    let (mut s, card, _, ids) = card();
    s.execute("comp.new", json!({"name": "Outer", "width": 64, "height": 64, "frameRate": 30, "duration": 2})).unwrap();
    let outer = s.active_comp_id().unwrap();
    let inst = s.execute("layer.addItem", json!({"item": card.0})).unwrap()["layer"].as_u64().unwrap();
    s.execute("essential.set", json!({"layer": inst, "control": ids["color"], "value": [0.0, 0.0, 1.0, 1.0]})).unwrap();
    let copy = ItemId(s.execute("project.duplicate", json!({"items": [outer.0]})).unwrap()["items"][0].as_u64().unwrap());
    let copied = s.project.comp(copy).unwrap().layers[0].id.0;
    assert_ne!(copied, inst);
    let find = |v: &Value| v["controls"].as_array().unwrap().iter().find(|c| c["control"] == ids["color"]).unwrap().clone();
    let c = find(&s.execute("essential.instance", json!({"comp": copy.0, "layer": copied})).unwrap());
    assert_eq!((c["overridden"].clone(), c["value"].clone()), (json!(true), json!([0.0, 0.0, 1.0, 1.0])));
    let o = find(&s.execute("essential.instance", json!({"comp": outer.0, "layer": inst})).unwrap());
    assert_eq!(o["overridden"], json!(true));
    let px = center(&s, copy);
    assert!(px[2] > 0.99 && px[0] < 0.01, "the copy's instance stays blue: {px:?}");
}
