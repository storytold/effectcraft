//! Project swatches (#3362): palettes of named colours with themes. A linked colour takes its
//! swatch's colour in its palette's theme, written into the value after every edit; writing a
//! value unlinks; deleting never leaves a link dangling; imported projects and templates bring
//! their swatches. Checked through renders, stored values, undo, saves and exports.

use effectcraft_project::{ColorSpace, ItemId, LayerId, Project};
use effectcraft_time::Tick;
use serde_json::{Value, json};

use crate::Session;
use crate::render::RenderOpts;

const FILL: &str = "effects/ec.generate.fill/color";
const NAVY: [f32; 3] = [32.0 / 255.0, 48.0 / 255.0, 96.0 / 255.0];
const TEAL: [f32; 3] = [32.0 / 255.0, 176.0 / 255.0, 160.0 / 255.0];
const SAND: [f32; 3] = [192.0 / 255.0, 160.0 / 255.0, 64.0 / 255.0];

/// A 16x16 comp with a white solid under a Fill effect (red by default).
fn setup() -> (Session, ItemId, u64) {
    let mut s = Session::default();
    let comp = run(&mut s, "comp.new", json!({"width": 16, "height": 16, "frameRate": 25, "duration": 2}))["comp"].as_u64().unwrap();
    let l = run(&mut s, "layer.newSolid", json!({"color": "#ffffff"}))["layer"].as_u64().unwrap();
    run(&mut s, "effect.apply", json!({"layers": [l], "effect": "ec.generate.fill"}));
    (s, ItemId(comp), l)
}

fn px(s: &Session, comp: ItemId) -> [f32; 4] {
    s.render(comp, Tick::from_seconds_f64(0.5), RenderOpts::default()).get(8, 8)
}

fn close(p: [f32; 4], want: [f32; 3]) -> bool {
    (0..3).all(|i| (p[i] - want[i]).abs() < 0.01)
}

fn run(s: &mut Session, id: &str, p: Value) -> Value {
    s.execute_checked(id, p).unwrap_or_else(|e| panic!("{id}: {e}"))
}

/// The Fill colour property of layer `l` in the active comp, as stored.
fn fill(s: &Session, l: u64) -> effectcraft_project::Property {
    let lay = s.active_comp().unwrap().layer(LayerId(l)).unwrap();
    lay.props.prop(&crate::cmd::resolve_effect_path(lay, FILL)).unwrap().clone()
}

fn stored(s: &Session, l: u64) -> [f64; 4] {
    match fill(s, l).value {
        effectcraft_project::Value::Color(c) => c,
        v => panic!("not a colour: {v:?}"),
    }
}

fn rgb(c: [f64; 4]) -> [f32; 4] {
    [c[0] as f32, c[1] as f32, c[2] as f32, c[3] as f32]
}

/// The item id of the solid layer `l` uses.
fn solid_item(s: &Session, l: u64) -> u64 {
    s.active_comp().unwrap().layer(LayerId(l)).unwrap().source.item().unwrap().0
}

fn solid_color(s: &Session, item: u64) -> [f32; 3] {
    match &s.project.item(ItemId(item)).unwrap().kind {
        effectcraft_project::ItemKind::Solid(so) => so.color,
        _ => panic!("not a solid"),
    }
}

#[test]
fn a_linked_colour_follows_its_swatch_and_its_palettes_theme() {
    let (mut s, comp, l) = setup();
    assert!(close(px(&s, comp), [1.0, 0.0, 0.0]), "Fill's own red");
    run(&mut s, "swatch.newPalette", json!({"name": "Brand", "themes": ["Light", "Dark", "Event"]}));
    let navy = run(&mut s, "swatch.new", json!({"name": "Navy", "color": "#203060", "palette": "Brand"}))["id"].as_u64().unwrap();
    run(&mut s, "swatch.link", json!({"layer": l, "path": FILL, "swatch": "Navy"}));
    assert!(close(px(&s, comp), NAVY), "{:?}", px(&s, comp));
    // The colour is in the stored value too, for everything that reads it.
    assert!(close(rgb(stored(&s, l)), NAVY));

    // Editing the swatch recolours the link.
    run(&mut s, "swatch.edit", json!({"swatch": navy, "color": [0.0, 0.0, 1.0]}));
    assert!(close(px(&s, comp), [0.0, 0.0, 1.0]));

    // A theme gives the swatch another colour; a theme without one shows its own.
    run(&mut s, "swatch.edit", json!({"swatch": "Navy", "theme": "Dark", "themeColor": "#20b0a0"}));
    run(&mut s, "swatch.setTheme", json!({"palette": "Brand", "theme": "Dark"}));
    assert!(close(px(&s, comp), TEAL));
    run(&mut s, "swatch.setTheme", json!({"palette": "Brand", "theme": "Event"}));
    assert!(close(px(&s, comp), [0.0, 0.0, 1.0]), "Event falls back to the swatch's own colour");

    // A second palette switches on its own.
    run(&mut s, "swatch.newPalette", json!({"name": "Sponsor", "themes": ["A", "B"]}));
    run(&mut s, "swatch.new", json!({"name": "Accent", "color": "#c0a040", "palette": "Sponsor"}));
    run(&mut s, "swatch.edit", json!({"swatch": "Accent", "theme": "B", "themeColor": "#203060"}));
    let l2 = run(&mut s, "layer.newSolid", json!({"color": "#000000"}))["layer"].as_u64().unwrap();
    run(&mut s, "effect.apply", json!({"layers": [l2], "effect": "ec.generate.fill"}));
    run(&mut s, "swatch.link", json!({"layer": l2, "path": FILL, "swatch": "Sponsor/Accent"}));
    run(&mut s, "swatch.setTheme", json!({"palette": "Sponsor", "theme": "B"}));
    assert!(close(rgb(stored(&s, l2)), NAVY), "Sponsor shows B");
    assert!(close(rgb(stored(&s, l)), [0.0, 0.0, 1.0]), "Brand still shows Event");

    let list = run(&mut s, "swatch.list", json!({}));
    assert_eq!(list["palettes"][0]["themeName"], json!("Event"));
    assert_eq!(list["palettes"][1]["themeName"], json!("B"));
    assert_eq!(list["swatches"][0]["uses"], json!(1));
    assert_eq!(list["swatches"][0]["key"].as_str().map(str::len), Some(32));
}

#[test]
fn writing_a_linked_value_unlinks_it() {
    let (mut s, comp, l) = setup();
    run(&mut s, "swatch.new", json!({"name": "Navy", "color": "#203060"}));
    run(&mut s, "swatch.link", json!({"layer": l, "path": FILL, "swatch": "Navy"}));
    // A script's setValue goes through prop.set: the written value wins and the link goes.
    run(&mut s, "prop.set", json!({"layer": l, "path": FILL, "value": [0.0, 1.0, 0.0, 1.0]}));
    assert_eq!(fill(&s, l).swatch, None);
    assert!(close(px(&s, comp), [0.0, 1.0, 0.0]));
    // So a later swatch edit leaves it alone.
    run(&mut s, "swatch.edit", json!({"swatch": "Navy", "color": "#20b0a0"}));
    assert!(close(px(&s, comp), [0.0, 1.0, 0.0]));

    // A solid edited while linked unlinks the same way.
    let item = solid_item(&s, l);
    run(&mut s, "swatch.link", json!({"item": item, "swatch": "Navy"}));
    assert!(close([solid_color(&s, item)[0], solid_color(&s, item)[1], solid_color(&s, item)[2], 1.0], TEAL));
    run(&mut s, "file.replaceWithSolid", json!({"item": item, "color": "#c0a040"}));
    assert_eq!(s.project.item(ItemId(item)).unwrap().swatch, None, "the written colour wins");
    let c = solid_color(&s, item);
    assert!(close([c[0], c[1], c[2], 1.0], SAND));
}

/// Two green keys on the Fill colour of layer `l`.
fn key_green(s: &mut Session, l: u64) {
    run(s, "prop.addKey", json!({"layer": l, "path": FILL, "time": 0, "value": [0.0, 1.0, 0.0, 1.0]}));
    run(s, "prop.addKey", json!({"layer": l, "path": FILL, "time": 1, "value": [0.0, 1.0, 0.0, 1.0]}));
}

#[test]
fn an_animated_colour_cannot_be_linked_and_nothing_changes() {
    let (mut s, comp, l) = setup();
    key_green(&mut s, l);
    run(&mut s, "swatch.new", json!({"name": "Navy", "color": "#203060"}));
    let before = s.project.clone();
    let e = s.execute_checked("swatch.link", json!({"layer": l, "path": FILL, "swatch": "Navy"})).unwrap_err().to_string();
    assert!(e.contains("is animated: remove its keyframes"), "{e}");
    assert!(s.project.same_content(&before), "the project is unchanged");
    assert_eq!((fill(&s, l).swatch, fill(&s, l).keys.len()), (None, 2));
    assert!(close(px(&s, comp), [0.0, 1.0, 0.0]), "the keys still play");
    // adopt leaves it alone as well.
    run(&mut s, "swatch.edit", json!({"swatch": "Navy", "color": [0.0, 1.0, 0.0]}));
    assert_eq!(run(&mut s, "swatch.adopt", json!({}))["properties"], json!(0));
}

#[test]
fn a_colour_with_an_expression_cannot_be_linked_and_nothing_changes() {
    let (mut s, _, l) = setup();
    run(&mut s, "prop.setExpression", json!({"layer": l, "path": FILL, "expression": "[0, 1, 0, 1]"}));
    run(&mut s, "swatch.new", json!({"name": "Navy", "color": "#203060"}));
    let before = s.project.clone();
    let e = s.execute_checked("swatch.link", json!({"layer": l, "path": FILL, "swatch": "Navy"})).unwrap_err().to_string();
    assert!(e.contains("has an expression: remove it to link it to a swatch"), "{e}");
    assert!(s.project.same_content(&before), "the project is unchanged");
    assert_eq!(fill(&s, l).swatch, None);
    assert!(fill(&s, l).has_expression(), "the expression is kept");
}

#[test]
fn an_expression_added_to_a_linked_colour_unlinks_it_and_keeps_its_value() {
    let (mut s, comp, l) = setup();
    run(&mut s, "swatch.new", json!({"name": "Navy", "color": "#203060"}));
    run(&mut s, "swatch.link", json!({"layer": l, "path": FILL, "swatch": "Navy"}));
    assert!(close(px(&s, comp), NAVY));
    run(&mut s, "prop.setExpression", json!({"layer": l, "path": FILL, "expression": "[0, 1, 0, 1]"}));
    assert_eq!(fill(&s, l).swatch, None, "linked colours are static");
    assert!(fill(&s, l).has_expression(), "the expression is kept");
    assert!(close(px(&s, comp), NAVY), "the value stays what the swatch showed");
}

#[test]
fn a_linked_colour_exports_as_a_static_colour() {
    let (mut s, comp, l) = setup();
    let keyframes = |s: &mut Session| run(s, "file.exportAep", json!({"path": "unused.aep", "dryRun": true}))["report"]["exported"]["keyframes"].as_u64();
    let lottie = |s: &Session| {
        let opts = effectcraft_lottie::ExportOptions::default();
        effectcraft_lottie::export_comp(&s.project, comp, &opts, &|_| None).unwrap().to_string_compact()
    };
    let plain = lottie(&s);
    run(&mut s, "swatch.new", json!({"name": "Navy", "color": "#203060"}));
    run(&mut s, "swatch.link", json!({"layer": l, "path": FILL, "swatch": "Navy"}));
    assert_eq!(keyframes(&mut s), Some(0), "the .aep gets the colour");
    let linked = lottie(&s);
    assert_ne!(linked, plain, "the swatch's colour is exported");
    assert!(!linked.contains("\"k\":[{"), "no keyframed property in the Lottie file: {linked}");
}

#[test]
fn deleting_a_swatch_keeps_the_colours_it_showed_and_undo_brings_it_back() {
    let (mut s, comp, l) = setup();
    let item = solid_item(&s, l);
    run(&mut s, "swatch.new", json!({"name": "Teal", "color": "#20b0a0"}));
    run(&mut s, "swatch.link", json!({"layer": l, "path": FILL, "swatch": "Teal"}));
    run(&mut s, "swatch.link", json!({"item": item, "swatch": "Teal"}));
    let r = run(&mut s, "swatch.delete", json!({"swatch": "Teal"}));
    assert_eq!(r["unlinked"], json!(2));
    // No link is left pointing at nothing, and nothing changes colour.
    assert_eq!(fill(&s, l).swatch, None);
    assert!(s.project.items.values().all(|it| it.swatch.is_none()));
    assert!(close(px(&s, comp), TEAL));
    let c = solid_color(&s, item);
    assert!(close([c[0], c[1], c[2], 1.0], TEAL));
    // One undo brings the swatch and both links back.
    run(&mut s, "edit.undo", json!({}));
    let u = run(&mut s, "swatch.usage", json!({"swatch": "Teal"}));
    assert_eq!((u["uses"].as_array().unwrap().len(), u["solids"].as_array().unwrap().len()), (1, 1));

    // With a replacement, what was linked links to it instead.
    run(&mut s, "swatch.new", json!({"name": "Sand", "color": "#c0a040"}));
    let r = run(&mut s, "swatch.delete", json!({"swatch": "Teal", "replaceWith": "Sand"}));
    assert_eq!(r["relinked"], json!(2));
    assert!(close(px(&s, comp), SAND));
    assert_eq!(run(&mut s, "swatch.usage", json!({"swatch": "Sand"}))["solids"].as_array().unwrap().len(), 1);
}

#[test]
fn one_undo_of_a_theme_switch_restores_linked_solids_and_properties() {
    let (mut s, comp, l) = setup();
    let item = solid_item(&s, l);
    run(&mut s, "swatch.newPalette", json!({"name": "Brand", "themes": ["Light", "Dark"]}));
    run(&mut s, "swatch.new", json!({"name": "Navy", "color": "#203060"}));
    run(&mut s, "swatch.edit", json!({"swatch": "Navy", "theme": "Dark", "themeColor": "#20b0a0"}));
    run(&mut s, "swatch.link", json!({"item": item, "swatch": "Navy"}));
    run(&mut s, "swatch.link", json!({"layer": l, "path": FILL, "swatch": "Navy"}));
    run(&mut s, "swatch.setTheme", json!({"palette": "Brand", "theme": "Dark"}));
    let c = solid_color(&s, item);
    assert!(close([c[0], c[1], c[2], 1.0], TEAL));
    assert!(close(px(&s, comp), TEAL));
    run(&mut s, "edit.undo", json!({}));
    let c = solid_color(&s, item);
    assert!(close([c[0], c[1], c[2], 1.0], NAVY), "the solid is back: {c:?}");
    assert!(close(rgb(stored(&s, l)), NAVY), "and the property");
    assert!(close(px(&s, comp), NAVY));
}

#[test]
fn deleting_a_base_theme_keeps_every_other_theme_as_it_looked() {
    let (mut s, _, l) = setup();
    run(&mut s, "swatch.newPalette", json!({"name": "Brand", "themes": ["Light", "Dark", "Event"]}));
    run(&mut s, "swatch.new", json!({"name": "Navy", "color": "#203060"}));
    run(&mut s, "swatch.edit", json!({"swatch": "Navy", "theme": "Dark", "themeColor": "#20b0a0"}));
    run(&mut s, "swatch.link", json!({"layer": l, "path": FILL, "swatch": "Navy"}));
    run(&mut s, "swatch.deleteTheme", json!({"palette": "Brand", "theme": "Light"}));
    let pal = run(&mut s, "swatch.list", json!({}))["palettes"][0].clone();
    assert_eq!(pal["themes"][0]["name"], json!("Dark"), "Dark is the base now");
    assert!(close(rgb(stored(&s, l)), TEAL), "the base shows Dark's colour");
    // Event had no colour of its own: it showed Light's, and still does.
    run(&mut s, "swatch.setTheme", json!({"palette": "Brand", "theme": "Event"}));
    assert!(close(rgb(stored(&s, l)), NAVY));
    assert!(s.execute_checked("swatch.deleteTheme", json!({"palette": "Brand", "theme": "Dark"})).is_ok());
    assert!(s.execute_checked("swatch.deleteTheme", json!({"palette": "Brand", "theme": "Event"})).is_err(), "a palette keeps one theme");
}

#[test]
fn a_null_theme_colour_takes_a_theme_back_to_the_swatchs_own() {
    let (mut s, _, l) = setup();
    run(&mut s, "swatch.newPalette", json!({"name": "Brand", "themes": ["Light", "Dark"]}));
    run(&mut s, "swatch.new", json!({"name": "Navy", "color": "#203060"}));
    run(&mut s, "swatch.link", json!({"layer": l, "path": FILL, "swatch": "Navy"}));
    run(&mut s, "swatch.setTheme", json!({"palette": "Brand", "theme": "Dark"}));
    run(&mut s, "swatch.edit", json!({"swatch": "Navy", "theme": "Dark", "themeColor": "#20b0a0"}));
    assert!(close(rgb(stored(&s, l)), TEAL));
    run(&mut s, "swatch.edit", json!({"swatch": "Navy", "theme": "Dark", "themeColor": null}));
    assert!(close(rgb(stored(&s, l)), NAVY), "Dark shows the swatch's own colour again");
    // `themeColor: null` still needs its theme.
    assert!(s.execute_checked("swatch.edit", json!({"swatch": "Navy", "themeColor": null})).is_err());
}

#[test]
fn a_swatch_keeps_its_colour_when_the_working_space_changes() {
    let (mut s, _, l) = setup();
    run(&mut s, "swatch.new", json!({"name": "Navy", "color": "#203060"}));
    run(&mut s, "swatch.link", json!({"layer": l, "path": FILL, "swatch": "Navy"}));
    // Unmanaged: the swatch's numbers, as typed.
    let srgb = [32.0 / 255.0, 48.0 / 255.0, 96.0 / 255.0];
    assert!((0..3).all(|i| (stored(&s, l)[i] - srgb[i]).abs() < 1e-6));
    // Managed in a wide, linear working space: the same colour in that space's numbers.
    run(&mut s, "file.projectSettings", json!({"workingSpace": "acescg"}));
    let want =
        effectcraft_color::Conversion::new(ColorSpace::Srgb, false, ColorSpace::AcesCg, false).unwrap().apply([srgb[0] as f32, srgb[1] as f32, srgb[2] as f32]);
    let got = stored(&s, l);
    assert!((0..3).all(|i| (got[i] as f32 - want[i]).abs() < 1e-6), "{got:?} vs {want:?}");
    // Back to unmanaged: the numbers as typed again.
    run(&mut s, "file.projectSettings", json!({"workingSpace": "none"}));
    assert!((0..3).all(|i| (stored(&s, l)[i] - srgb[i]).abs() < 1e-6));
    // A swatch made in Display P3 converts from P3.
    run(&mut s, "swatch.new", json!({"name": "Wide", "color": [1.0, 0.0, 0.0], "space": "p3"}));
    run(&mut s, "swatch.link", json!({"layer": l, "path": FILL, "swatch": "Wide"}));
    run(&mut s, "file.projectSettings", json!({"workingSpace": "srgb"}));
    assert!(stored(&s, l)[0] > 1.0, "P3 red is outside sRGB: {:?}", stored(&s, l));
}

#[test]
fn an_essential_graphics_override_beats_a_link() {
    let mut s = Session::default();
    let card = ItemId(run(&mut s, "comp.new", json!({"name": "Card", "width": 16, "height": 16, "frameRate": 25, "duration": 2}))["comp"].as_u64().unwrap());
    let solid = run(&mut s, "layer.newSolid", json!({"color": "#ffffff"}))["layer"].as_u64().unwrap();
    run(&mut s, "effect.apply", json!({"layer": solid, "effect": "Fill"}));
    run(&mut s, "swatch.new", json!({"name": "Navy", "color": "#203060"}));
    run(&mut s, "swatch.link", json!({"layer": solid, "path": "effects/#1/color", "swatch": "Navy"}));
    let ctl = run(&mut s, "essential.addProperty", json!({"layer": solid, "path": "effects/#1/color", "name": "Card Color"}))["controls"][0].as_u64().unwrap();
    let show = ItemId(run(&mut s, "comp.new", json!({"name": "Show", "width": 16, "height": 16, "frameRate": 25, "duration": 2}))["comp"].as_u64().unwrap());
    let inst = run(&mut s, "layer.addItem", json!({"comp": show.0, "item": card.0, "time": 0.0}))["layer"].as_u64().unwrap();
    assert!(close(s.render(show, Tick::ZERO, RenderOpts::default()).get(8, 8), NAVY), "the instance shows the linked colour");
    run(&mut s, "essential.set", json!({"layer": inst, "control": ctl, "value": "#ffff00"}));
    assert!(close(s.render(show, Tick::ZERO, RenderOpts::default()).get(8, 8), [1.0, 1.0, 0.0]), "the instance's own colour wins");
}

#[test]
fn templates_and_imported_projects_bring_their_swatches() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/test-out/swatch-templates");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // A card whose Fill links to a swatch, exposed in Essential Graphics and exported.
    let (mut s, card, l) = setup();
    run(&mut s, "swatch.new", json!({"name": "Navy", "color": "#203060"}));
    run(&mut s, "swatch.link", json!({"layer": l, "path": FILL, "swatch": "Navy"}));
    run(&mut s, "essential.addProperty", json!({"layer": l, "path": FILL, "name": "Card Color"}));
    let tpl = dir.join("Card.ectemplate").to_string_lossy().to_string();
    run(&mut s, "essential.exportTemplate", json!({"comp": card.0, "path": tpl}));
    let proj = dir.join("Card.ecproj");
    std::fs::write(&proj, s.project.to_json()).unwrap();

    // Another project already has a "Navy" in the same palette, in another colour.
    let mut t = Session::default();
    run(&mut t, "comp.new", json!({"width": 16, "height": 16, "frameRate": 25, "duration": 2}));
    run(&mut t, "swatch.new", json!({"name": "Navy", "color": "#000000"}));
    let r = run(&mut t, "essential.importTemplate", json!({"path": tpl, "addToComp": false}));
    assert_eq!(r["swatches"]["renamed"][0], json!({"was": "Navy", "now": "Navy 2"}));
    assert!(r["warnings"][0].as_str().unwrap().contains("Navy 2"), "{r}");
    let toast = t.drain_events().into_iter().find_map(|e| match e {
        crate::Event::Toast { message, .. } => Some(message),
        _ => None,
    });
    assert!(toast.unwrap().contains("Navy 2"), "the toast names the new swatch");
    let tcomp = ItemId(r["comp"].as_u64().unwrap());
    // The template's link points at its own swatch, which recolours it.
    run(&mut t, "swatch.edit", json!({"swatch": "Navy 2", "color": "#20b0a0"}));
    assert!(close(t.render(tcomp, Tick::from_seconds_f64(0.5), RenderOpts::default()).get(8, 8), TEAL));
    // Importing it again finds the same swatch by its key: no third Navy.
    let r = run(&mut t, "essential.importTemplate", json!({"path": tpl, "addToComp": false}));
    assert_eq!(r["swatches"]["merged"], json!(["Navy"]));
    assert_eq!(t.project.swatches.list.len(), 2);

    // Import Project does the same.
    let r = run(&mut t, "file.importProject", json!({"path": proj.to_string_lossy()}));
    assert_eq!(r["swatches"]["merged"], json!(["Navy"]));
    let imported = ItemId(r["rootComps"][0].as_u64().unwrap());
    assert!(close(t.render(imported, Tick::from_seconds_f64(0.5), RenderOpts::default()).get(8, 8), TEAL), "linked to the project's Navy 2");
    // A fresh project takes the palette as it is.
    let mut u = Session::default();
    let r = run(&mut u, "file.importProject", json!({"path": proj.to_string_lossy()}));
    assert_eq!(r["swatches"]["added"], json!(["Navy"]));
    assert_eq!(u.project.swatches.list[0].key, s.project.swatches.list[0].key);
}

#[test]
fn links_and_swatches_survive_a_save_and_bad_input_is_refused() {
    let (mut s, _, l) = setup();
    run(&mut s, "swatch.new", json!({"name": "Navy", "color": "#203060"}));
    run(&mut s, "swatch.link", json!({"layer": l, "path": FILL, "swatch": "Navy"}));
    let back = Project::from_json(&s.project.to_json()).unwrap();
    assert_eq!(back.swatches, s.project.swatches);
    // A project without swatches writes no `swatches` field.
    assert!(!Project::default().to_json().contains("swatches"));
    run(&mut s, "swatch.newPalette", json!({"name": "Other"}));
    run(&mut s, "swatch.new", json!({"name": "Navy", "color": "#000000", "palette": "Other"}));
    for (id, p) in [
        ("swatch.new", json!({"name": "Navy", "color": "#000000"})),
        ("swatch.new", json!({"name": "X", "color": "#zz0000"})),
        ("swatch.new", json!({"name": "X", "color": [1.0, f64::MAX * 2.0]})),
        ("swatch.new", json!({"name": "X", "color": [1.0, 0.0, 0.0], "space": "cmyk"})),
        ("swatch.new", json!({"name": " ", "color": "#000000"})),
        ("swatch.link", json!({"layer": l, "path": "effects/ec.generate.fill/opacity", "swatch": "Palette/Navy"})),
        ("swatch.link", json!({"layer": l, "path": FILL, "swatch": "Nope"})),
        ("swatch.link", json!({"layer": l, "path": FILL, "swatch": "Navy"})),
        ("swatch.edit", json!({"swatch": "Palette/Navy", "themeColor": "#ffffff"})),
        ("swatch.newPalette", json!({"name": "Other"})),
        ("swatch.newPalette", json!({"name": "Third", "themes": ["A", "A"]})),
        ("swatch.setTheme", json!({"palette": "Other", "theme": "Nope"})),
        ("swatch.delete", json!({"swatch": "Palette/Navy", "replaceWith": "Palette/Navy"})),
    ] {
        assert!(s.execute_checked(id, p.clone()).is_err(), "{id} {p}");
    }
}

#[test]
fn adopt_links_the_colours_that_match_a_swatch() {
    let (mut s, comp, l) = setup();
    run(&mut s, "prop.set", json!({"layer": l, "path": FILL, "value": [32.0 / 255.0, 48.0 / 255.0, 96.0 / 255.0, 1.0]}));
    run(&mut s, "swatch.new", json!({"name": "Navy", "color": "#203060"}));
    run(&mut s, "swatch.new", json!({"name": "Teal", "color": "#20b0a0"}));
    let dry = run(&mut s, "swatch.adopt", json!({"dryRun": true}));
    assert_eq!(dry["linked"], json!(1));
    assert_eq!(run(&mut s, "swatch.usage", json!({"swatch": "Navy"}))["uses"].as_array().unwrap().len(), 0, "a dry run links nothing");
    let r = run(&mut s, "swatch.adopt", json!({}));
    assert_eq!(r["bySwatch"][0]["name"], json!("Navy"));
    // Adopted: a brand change now recolours it.
    run(&mut s, "swatch.edit", json!({"swatch": "Navy", "color": "#20b0a0"}));
    assert!(close(px(&s, comp), TEAL));
    assert!(s.execute_checked("swatch.adopt", json!({"tolerance": 2})).is_err());
}

#[test]
fn a_linked_solid_follows_its_swatch_and_adopt_finds_solids() {
    let mut s = Session::default();
    let comp = ItemId(run(&mut s, "comp.new", json!({"width": 16, "height": 16, "frameRate": 25, "duration": 2}))["comp"].as_u64().unwrap());
    let l = run(&mut s, "layer.newSolid", json!({"color": "#203060", "name": "Cell"}))["layer"].as_u64().unwrap();
    let item = solid_item(&s, l);
    run(&mut s, "swatch.newPalette", json!({"name": "Brand", "themes": ["Light", "Alternate"]}));
    run(&mut s, "swatch.new", json!({"name": "Navy", "color": "#203060"}));
    let r = run(&mut s, "swatch.adopt", json!({}));
    assert_eq!((r["solids"].clone(), r["properties"].clone()), (json!(1), json!(0)));
    run(&mut s, "swatch.edit", json!({"swatch": "Navy", "theme": "Alternate", "themeColor": "#c0a040"}));
    run(&mut s, "swatch.setTheme", json!({"palette": "Brand", "theme": "Alternate"}));
    assert!(close(px(&s, comp), SAND), "{:?}", px(&s, comp));
    assert_eq!(run(&mut s, "swatch.usage", json!({"swatch": "Navy"}))["solids"][0]["item"], json!(item));
    run(&mut s, "swatch.unlink", json!({"item": item}));
    run(&mut s, "swatch.setTheme", json!({"palette": "Brand", "theme": "Light"}));
    assert!(close(px(&s, comp), SAND), "unlinked: keeps its colour");
    run(&mut s, "swatch.link", json!({"item": item, "swatch": "Navy"}));
    assert!(close(px(&s, comp), NAVY));
}

#[test]
fn analysis_keys_follow_a_linked_colour_as_they_follow_a_typed_one() {
    // A Warp Stabilizer / Camera Tracker / Roto Brush analysis is keyed on the layer's frames: its
    // source among them. A swatch linked to the layer's solid changes them; another swatch, or a
    // swatch linked only to an effect parameter (which a typed value there wouldn't), doesn't.
    let (mut s, comp, l) = setup();
    let item = solid_item(&s, l);
    run(&mut s, "swatch.new", json!({"name": "Source", "color": "#ffffff"}));
    run(&mut s, "swatch.new", json!({"name": "Effect", "color": "#203060"}));
    run(&mut s, "swatch.new", json!({"name": "Other", "color": "#20b0a0"}));
    run(&mut s, "swatch.link", json!({"item": item, "swatch": "Source"}));
    run(&mut s, "swatch.link", json!({"layer": l, "path": FILL, "swatch": "Effect"}));
    let key = |s: &Session| {
        let layer = s.project.comp(comp).unwrap().layer(LayerId(l)).unwrap();
        crate::analysis::frames_key::signature(&s.project, comp, layer)
    };
    let before = key(&s);
    run(&mut s, "swatch.edit", json!({"swatch": "Other", "color": "#ffffff"}));
    assert_eq!(key(&s), before, "an unlinked swatch changes no frames");
    run(&mut s, "swatch.edit", json!({"swatch": "Effect", "color": "#ffffff"}));
    assert_eq!(key(&s), before, "an effect parameter isn't the layer's source frames");
    run(&mut s, "swatch.edit", json!({"swatch": "Source", "color": "#000000"}));
    assert_ne!(key(&s), before, "the source solid's swatch changes the frames");
}

/// A card comp whose Fill links to "Navy" and is exposed in Essential Graphics, and a show comp
/// with an instance of it: (session, show comp, instance layer, control id, card's solid layer).
fn card_and_instance() -> (Session, ItemId, u64, u64, u64) {
    let mut s = Session::default();
    run(&mut s, "comp.new", json!({"name": "Card", "width": 16, "height": 16, "frameRate": 25, "duration": 2}));
    let solid = run(&mut s, "layer.newSolid", json!({"color": "#ffffff"}))["layer"].as_u64().unwrap();
    run(&mut s, "effect.apply", json!({"layer": solid, "effect": "Fill"}));
    run(&mut s, "swatch.new", json!({"name": "Navy", "color": "#203060"}));
    run(&mut s, "swatch.link", json!({"layer": solid, "path": "effects/#1/color", "swatch": "Navy"}));
    let ctl = run(&mut s, "essential.addProperty", json!({"layer": solid, "path": "effects/#1/color", "name": "Card Color"}))["controls"][0].as_u64().unwrap();
    let card = s.active_comp_id().unwrap();
    let show = ItemId(run(&mut s, "comp.new", json!({"name": "Show", "width": 16, "height": 16, "frameRate": 25, "duration": 2}))["comp"].as_u64().unwrap());
    let inst = run(&mut s, "layer.addItem", json!({"comp": show.0, "item": card.0, "time": 0.0}))["layer"].as_u64().unwrap();
    (s, show, inst, ctl, solid)
}

/// What the instance's Essential Graphics control for `ctl` holds.
fn control_value(s: &Session, show: ItemId, inst: u64, ctl: u64) -> effectcraft_project::Value {
    let layer = s.project.comp(show).unwrap().layer(LayerId(inst)).unwrap();
    let g = effectcraft_project::essential::group(layer).unwrap();
    let mut found = None;
    g.walk("", &mut |_, p| {
        if effectcraft_project::essential::control_of(&p.match_id) == Some(ctl) {
            found = Some(p.value.clone());
        }
    });
    found.unwrap()
}

#[test]
fn an_essential_control_of_a_linked_colour_shows_a_swatch_edit_in_the_same_edit() {
    let (mut s, show, inst, ctl, _) = card_and_instance();
    run(&mut s, "swatch.newTheme", json!({"palette": "Palette", "name": "Dark"}));
    run(&mut s, "swatch.edit", json!({"swatch": "Navy", "theme": "Dark", "themeColor": "#20b0a0"}));
    let want = |c: [f32; 3]| effectcraft_project::Value::Color([f64::from(c[0]), f64::from(c[1]), f64::from(c[2]), 1.0]);
    let near = |v: effectcraft_project::Value, c: [f32; 3]| match (v, want(c)) {
        (effectcraft_project::Value::Color(a), effectcraft_project::Value::Color(b)) => (0..4).all(|i| (a[i] - b[i]).abs() < 0.01),
        _ => false,
    };
    run(&mut s, "swatch.edit", json!({"swatch": "Navy", "color": "#c0a040"}));
    assert!(near(control_value(&s, show, inst, ctl), SAND), "swatch.edit: {:?}", control_value(&s, show, inst, ctl));
    run(&mut s, "swatch.setTheme", json!({"palette": "Palette", "theme": "Dark"}));
    assert!(near(control_value(&s, show, inst, ctl), TEAL), "swatch.setTheme: {:?}", control_value(&s, show, inst, ctl));
}

#[test]
fn a_control_that_writes_into_a_linked_colour_unlinks_it_and_the_written_colour_stays() {
    // Two Fill colours driven by one Essential Graphics control, the main one linked to Navy.
    let (mut s, _, a) = setup();
    let b = run(&mut s, "layer.newSolid", json!({"color": "#ffffff"}))["layer"].as_u64().unwrap();
    run(&mut s, "effect.apply", json!({"layers": [b], "effect": "ec.generate.fill"}));
    run(&mut s, "swatch.new", json!({"name": "Navy", "color": "#203060"}));
    run(&mut s, "swatch.link", json!({"layer": a, "path": FILL, "swatch": "Navy"}));
    let ctl = run(&mut s, "essential.addProperty", json!({"layer": a, "path": FILL, "name": "Card Color"}))["controls"][0].as_u64().unwrap();
    run(&mut s, "essential.linkProperty", json!({"control": ctl, "layer": b, "path": FILL}));
    // Writing the other one: the control passes the colour to the linked one, which unlinks.
    run(&mut s, "prop.set", json!({"layer": b, "path": FILL, "value": [1.0, 0.0, 0.0, 1.0]}));
    assert_eq!(fill(&s, a).swatch, None, "the control wrote into it");
    // An unrelated edit of the comp doesn't bring the swatch colour back over the written one.
    run(&mut s, "prop.set", json!({"layer": a, "path": "transform/opacity", "value": 90}));
    assert_eq!(fill(&s, a).value, effectcraft_project::Value::Color([1.0, 0.0, 0.0, 1.0]));
    assert_eq!(fill(&s, b).value, effectcraft_project::Value::Color([1.0, 0.0, 0.0, 1.0]));
}

#[test]
fn setting_a_key_on_a_linked_colour_unlinks_it_and_the_key_applies() {
    let (mut s, comp, l) = setup();
    run(&mut s, "swatch.new", json!({"name": "Navy", "color": "#203060"}));
    run(&mut s, "swatch.link", json!({"layer": l, "path": FILL, "swatch": "Navy"}));
    run(&mut s, "prop.addKey", json!({"layer": l, "path": FILL, "time": 0, "value": [0.0, 1.0, 0.0, 1.0]}));
    assert_eq!(fill(&s, l).swatch, None, "a new key unlinks");
    assert!(close(px(&s, comp), [0.0, 1.0, 0.0]), "and applies: {:?}", px(&s, comp));
    // (A script's setValueAtTime calls prop.addKey.) With its key removed it links again, and
    // a key written then unlinks it again.
    run(&mut s, "prop.toggleKey", json!({"layer": l, "path": FILL}));
    assert!(fill(&s, l).keys.is_empty());
    run(&mut s, "swatch.link", json!({"layer": l, "path": FILL, "swatch": "Navy"}));
    assert!(close(px(&s, comp), NAVY));
    run(&mut s, "prop.addKey", json!({"layer": l, "path": FILL, "time": 0, "value": [1.0, 1.0, 0.0, 1.0]}));
    assert_eq!(fill(&s, l).swatch, None, "a key written unlinks");
    assert!(close(px(&s, comp), [1.0, 1.0, 0.0]));
}

#[test]
fn toggling_a_keyframe_on_a_linked_colour_unlinks_it_and_keeps_the_colour() {
    let (mut s, comp, l) = setup();
    run(&mut s, "swatch.new", json!({"name": "Navy", "color": "#203060"}));
    run(&mut s, "swatch.link", json!({"layer": l, "path": FILL, "swatch": "Navy"}));
    run(&mut s, "prop.toggleKey", json!({"layer": l, "path": FILL}));
    assert_eq!((fill(&s, l).keys.len(), fill(&s, l).swatch), (1, None));
    assert!(close(rgb(stored(&s, l)), NAVY));
    assert!(close(px(&s, comp), NAVY));
}

#[test]
fn adopt_leaves_a_colour_that_only_matches_in_rgb_but_not_in_alpha() {
    let (mut s, _, l) = setup();
    run(&mut s, "prop.set", json!({"layer": l, "path": FILL, "value": [32.0 / 255.0, 48.0 / 255.0, 96.0 / 255.0, 0.5]}));
    run(&mut s, "swatch.new", json!({"name": "Navy", "color": "#203060"}));
    assert_eq!(run(&mut s, "swatch.adopt", json!({}))["properties"], json!(0), "half transparent is not the opaque swatch");
    assert_eq!(fill(&s, l).swatch, None);
    assert_eq!(stored(&s, l)[3], 0.5);
    run(&mut s, "swatch.new", json!({"name": "Navy half", "color": [32.0 / 255.0, 48.0 / 255.0, 96.0 / 255.0, 0.5]}));
    assert_eq!(run(&mut s, "swatch.adopt", json!({}))["properties"], json!(1), "the half transparent swatch is");
}

#[test]
fn a_swatch_edit_changes_the_disk_cache_key_of_the_comp_that_links_it_and_no_other() {
    use effectcraft_render::disk_cache::comp_content_key;
    let (mut s, linked, l) = setup();
    run(&mut s, "swatch.new", json!({"name": "Navy", "color": "#203060"}));
    run(&mut s, "swatch.link", json!({"layer": l, "path": FILL, "swatch": "Navy"}));
    let plain = ItemId(run(&mut s, "comp.new", json!({"name": "Plain", "width": 16, "height": 16, "frameRate": 25, "duration": 2}))["comp"].as_u64().unwrap());
    let pl = run(&mut s, "layer.newSolid", json!({"color": "#ffffff"}))["layer"].as_u64().unwrap();
    run(&mut s, "effect.apply", json!({"layers": [pl], "effect": "ec.generate.fill"}));
    let keys = |s: &Session| (comp_content_key(&s.project, linked), comp_content_key(&s.project, plain));
    let before = keys(&s);
    run(&mut s, "swatch.edit", json!({"swatch": "Navy", "color": "#20b0a0"}));
    let after = keys(&s);
    assert_ne!(after.0, before.0, "the frames of the comp that links the swatch are new");
    assert_eq!(after.1, before.1, "a comp that doesn't link it keeps its frames");
    // The same for a theme switch.
    run(&mut s, "swatch.newTheme", json!({"palette": "Palette", "name": "Dark"}));
    run(&mut s, "swatch.edit", json!({"swatch": "Navy", "theme": "Dark", "themeColor": "#c0a040"}));
    let before = keys(&s);
    run(&mut s, "swatch.setTheme", json!({"palette": "Palette", "theme": "Dark"}));
    assert_ne!(keys(&s).0, before.0);
    assert_eq!(keys(&s).1, before.1);
}

#[test]
fn an_instance_control_cannot_be_linked_and_nothing_changes() {
    let (mut s, show, inst, ctl, _) = card_and_instance();
    run(&mut s, "swatch.new", json!({"name": "Sand", "color": "#c0a040"}));
    let before = control_value(&s, show, inst, ctl);
    let layer = s.project.comp(show).unwrap().layer(LayerId(inst)).unwrap();
    let mut uid = None;
    effectcraft_project::essential::group(layer).unwrap().walk("", &mut |_, p| {
        if effectcraft_project::essential::control_of(&p.match_id) == Some(ctl) {
            uid = Some(p.uid);
        }
    });
    let json_before = s.project.to_json();
    let err = s.execute_checked("swatch.link", json!({"comp": show.0, "layer": inst, "prop": uid.unwrap(), "swatch": "Sand"})).unwrap_err().to_string();
    assert!(err.contains("source comp"), "{err}");
    assert_eq!(control_value(&s, show, inst, ctl), before);
    assert_eq!(s.project.to_json(), json_before);
}

#[test]
fn adopt_leaves_essential_properties_controls_alone() {
    let (mut s, show, inst, ctl, _) = card_and_instance();
    // The instance's control holds a colour that matches a swatch.
    run(&mut s, "swatch.new", json!({"name": "Sand", "color": "#c0a040"}));
    run(&mut s, "essential.set", json!({"layer": inst, "control": ctl, "value": "#c0a040"}));
    let json_before = s.project.to_json();
    let r = run(&mut s, "swatch.adopt", json!({"comp": show.0}));
    assert_eq!(r["properties"], json!(0), "{r}");
    assert_eq!(r["linked"], json!(0), "{r}");
    assert_eq!(s.project.to_json(), json_before);
}

#[test]
fn an_import_with_no_room_says_what_it_left_out() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/test-out/swatch-no-room");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let (mut s, card, l) = setup();
    run(&mut s, "swatch.new", json!({"name": "Navy", "color": "#203060"}));
    run(&mut s, "swatch.newTheme", json!({"palette": "Palette", "name": "Dark"}));
    run(&mut s, "swatch.link", json!({"layer": l, "path": FILL, "swatch": "Navy"}));
    run(&mut s, "essential.addProperty", json!({"layer": l, "path": FILL, "name": "Card Color"}));
    let tpl = dir.join("Card.ectemplate").to_string_lossy().to_string();
    run(&mut s, "essential.exportTemplate", json!({"comp": card.0, "path": tpl}));
    let proj = dir.join("Card.ecproj");
    std::fs::write(&proj, s.project.to_json()).unwrap();

    // The project's palette holds as many themes as it can.
    let mut t = Session::default();
    run(&mut t, "comp.new", json!({"width": 16, "height": 16, "frameRate": 25, "duration": 2}));
    run(&mut t, "swatch.new", json!({"name": "Navy", "color": "#203060"}));
    let mut next = t.project.next_id + 1000;
    while t.project.swatches.palettes[0].themes.len() < effectcraft_project::swatches::MAX_THEMES {
        let id = next;
        next += 1;
        let name = format!("Filler {next}");
        std::sync::Arc::make_mut(&mut t.project).swatches.palettes[0].themes.push(effectcraft_project::swatches::Theme { id, name });
    }
    let toast = |t: &mut Session| {
        t.drain_events().into_iter().find_map(|e| match e {
            crate::Event::Toast { message, .. } => Some(message),
            _ => None,
        })
    };
    let r = run(&mut t, "essential.importTemplate", json!({"path": tpl, "addToComp": false}));
    assert_eq!(r["swatches"]["skipped"], json!(["Dark (theme of Palette)"]));
    let msg = toast(&mut t).unwrap();
    assert!(msg.contains("left out") && msg.contains("themes") && msg.contains("Dark (theme of Palette)"), "{msg}");
    assert_eq!(r["warnings"].as_array().unwrap().len(), 1);
    run(&mut t, "file.importProject", json!({"path": proj.to_string_lossy()}));
    let msg = toast(&mut t).unwrap();
    assert!(msg.contains("left out") && msg.contains("themes") && msg.contains("Dark (theme of Palette)"), "{msg}");
}

#[test]
fn duplicating_a_linked_solid_keeps_the_link_and_deleting_it_leaves_none() {
    let (mut s, _, l) = setup();
    let item = solid_item(&s, l);
    run(&mut s, "swatch.new", json!({"name": "Navy", "color": "#203060"}));
    run(&mut s, "swatch.link", json!({"item": item, "swatch": "Navy"}));
    let copy = run(&mut s, "project.duplicate", json!({"items": [item]}))["items"][0].as_u64().unwrap();
    assert!(s.project.item(ItemId(copy)).is_some_and(|it| it.swatch.is_some()), "the copy is linked");
    assert_eq!(run(&mut s, "swatch.usage", json!({"swatch": "Navy"}))["solids"].as_array().map(Vec::len), Some(2));
    // The copy follows a swatch edit.
    run(&mut s, "swatch.edit", json!({"swatch": "Navy", "color": "#20b0a0"}));
    let c = solid_color(&s, copy);
    assert!(close([c[0], c[1], c[2], 1.0], TEAL), "{c:?}");
    // Deleting a linked solid leaves no link behind, and the swatch counts one use less.
    run(&mut s, "project.delete", json!({"items": [copy]}));
    assert!(s.project.item(ItemId(copy)).is_none());
    assert_eq!(run(&mut s, "swatch.usage", json!({"swatch": "Navy"}))["solids"].as_array().map(Vec::len), Some(1));
    assert_eq!(run(&mut s, "swatch.list", json!({}))["swatches"][0]["uses"], json!(1));
}

#[test]
fn a_saved_preset_keeps_colours_and_drops_links_to_swatches_of_another_project() {
    let (mut s, _, l) = setup();
    run(&mut s, "swatch.new", json!({"name": "Navy", "color": "#203060"}));
    run(&mut s, "swatch.link", json!({"layer": l, "path": FILL, "swatch": "Navy"}));
    let lay = s.active_comp().unwrap().layer(LayerId(l)).unwrap().clone();
    let fx = lay.effects().unwrap().groups().next().unwrap().uid;
    s.state.selected_layers = vec![LayerId(l)];
    s.state.selected_props = vec![(LayerId(l), fx)];
    let file = std::env::temp_dir().join(format!("ec-swatch-preset-{}.ecpreset", std::process::id()));
    run(&mut s, "anim.savePreset", json!({"path": file}));
    let text = std::fs::read_to_string(&file).unwrap();
    std::fs::remove_file(&file).unwrap();
    assert!(!text.contains("\"swatch\""), "the preset holds no link: {text}");

    // Another project, where the same id names a different swatch.
    let mut t = Session::default();
    run(&mut t, "comp.new", json!({"width": 16, "height": 16, "frameRate": 25, "duration": 2}));
    let m = run(&mut t, "layer.newSolid", json!({"color": "#ffffff"}))["layer"].as_u64().unwrap();
    let other = run(&mut t, "swatch.new", json!({"name": "Sand", "color": "#c0a040"}))["id"].as_u64().unwrap();
    // A preset written by a build that kept the link names that swatch id.
    let mut preset: Value = serde_json::from_str(&text).unwrap();
    fn link(v: &mut Value, id: u64) {
        match v {
            Value::Object(o) => {
                if o.contains_key("value") && o.get("match") == Some(&json!("color")) {
                    o.insert("swatch".into(), json!(id));
                }
                o.values_mut().for_each(|x| link(x, id));
            }
            Value::Array(a) => a.iter_mut().for_each(|x| link(x, id)),
            _ => {}
        }
    }
    link(&mut preset, other);
    assert!(preset.to_string().contains("\"swatch\""), "the test preset carries a link");
    run(&mut t, "anim.applyPreset", json!({"preset": preset, "layers": [m]}));
    let lay = t.active_comp().unwrap().layer(LayerId(m)).unwrap();
    let mut colour = None;
    lay.props.walk("", &mut |_, pr| {
        if pr.match_id == "color" {
            colour = Some((pr.swatch, pr.value.clone()));
        }
    });
    let (swatch, value) = colour.expect("the Fill's colour");
    assert_eq!(swatch, None, "nothing links to the unrelated swatch");
    assert_eq!(value, effectcraft_project::Value::Color(stored(&s, l)), "the colour stays the preset's, not Sand");
}

/// The uid of the first effect on layer `l` in the active comp.
fn first_effect(s: &Session, l: u64) -> u64 {
    s.active_comp().unwrap().layer(LayerId(l)).unwrap().effects().unwrap().groups().next().unwrap().uid
}

/// The colour property of the Fill effect `fx` on layer `l` in the active comp, and its colour.
fn fx_fill(s: &Session, l: u64, fx: u64) -> (effectcraft_project::Property, [f32; 4]) {
    let lay = s.active_comp().unwrap().layer(LayerId(l)).unwrap();
    let pr = lay.effects().unwrap().groups().find(|g| g.uid == fx).unwrap().get("color").unwrap().clone();
    let effectcraft_project::Value::Color(c) = pr.value else { panic!("not a colour: {:?}", pr.value) };
    (pr, rgb(c))
}

#[test]
fn copied_effects_dont_carry_swatch_links_into_another_project() {
    // Another project, where the same id names a different swatch.
    let (mut t, _, m) = setup();
    let sand = run(&mut t, "swatch.new", json!({"name": "Sand", "color": "#c0a040"}))["id"].as_u64().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let other = dir.path().join("other.ecproj");
    run(&mut t, "file.saveAs", json!({"path": other.to_string_lossy()}));

    let (mut s, _, l) = setup();
    let navy = run(&mut s, "swatch.new", json!({"name": "Navy", "color": "#203060"}))["id"].as_u64().unwrap();
    assert_eq!(navy, sand, "both projects gave their swatch the same id");
    run(&mut s, "swatch.link", json!({"layer": l, "path": FILL, "swatch": "Navy"}));
    s.state.selected_props = vec![(LayerId(l), first_effect(&s, l))];
    run(&mut s, "edit.copy", json!({}));

    run(&mut s, "file.open", json!({"path": other.to_string_lossy()}));
    let fx = run(&mut s, "effect.paste", json!({"layers": [m]}))["effects"][0].as_u64().unwrap();
    let (pr, colour) = fx_fill(&s, m, fx);
    assert_eq!(pr.swatch, None, "nothing links to the unrelated swatch");
    assert!(close(colour, NAVY), "the colour stays the copied one, not Sand: {colour:?}");
}

#[test]
fn a_copied_effect_pasted_after_its_palette_is_deleted_is_not_linked() {
    let (mut s, _, l) = setup();
    run(&mut s, "swatch.new", json!({"name": "Navy", "color": "#203060"}));
    run(&mut s, "swatch.link", json!({"layer": l, "path": FILL, "swatch": "Navy"}));
    s.state.selected_props = vec![(LayerId(l), first_effect(&s, l))];
    run(&mut s, "edit.copy", json!({}));
    // The last palette goes, so the project has no swatches when the copy is pasted.
    run(&mut s, "swatch.deletePalette", json!({"palette": "Palette"}));
    assert!(s.project.swatches.is_empty());
    let fx = run(&mut s, "effect.paste", json!({"layers": [l]}))["effects"][0].as_u64().unwrap();
    let (pr, colour) = fx_fill(&s, l, fx);
    assert_eq!(pr.swatch, None, "no link to a swatch that is gone");
    assert!(close(colour, NAVY), "the colour stays the copied one: {colour:?}");
}

#[test]
fn a_copied_layer_pasted_after_its_palette_is_deleted_is_not_linked() {
    let (mut s, _, l) = setup();
    let navy = run(&mut s, "swatch.new", json!({"name": "Navy", "color": "#203060"}))["id"].as_u64().unwrap();
    run(&mut s, "swatch.link", json!({"layer": l, "path": FILL, "swatch": "Navy"}));
    run(&mut s, "edit.copy", json!({"layers": [l]}));
    let kept = run(&mut s, "edit.paste", json!({}))[0].as_u64().unwrap();
    assert_eq!(fill(&s, kept).swatch, Some(navy), "a copy pasted while Navy is there stays linked");
    run(&mut s, "swatch.deletePalette", json!({"palette": "Palette"}));
    assert!(s.project.swatches.is_empty());
    let pasted = run(&mut s, "edit.paste", json!({}))[0].as_u64().unwrap();
    assert_eq!(fill(&s, pasted).swatch, None, "no link to a swatch that is gone");
    assert!(close(rgb(stored(&s, pasted)), NAVY), "the colour stays the copied one");
}

/// The uid of shape layer `l`'s top item, and its first colour property.
fn shape_fill(s: &Session, l: u64) -> (u64, effectcraft_project::Property) {
    let item = s.active_comp().unwrap().layer(LayerId(l)).unwrap().props.sub("contents").unwrap().groups().next().unwrap();
    let mut colour = None;
    item.walk("", &mut |_, pr| {
        if colour.is_none() && matches!(pr.value, effectcraft_project::Value::Color(_)) {
            colour = Some(pr.clone());
        }
    });
    (item.uid, colour.unwrap())
}

#[test]
fn a_copied_shape_item_pasted_after_its_palette_is_deleted_is_not_linked() {
    let (mut s, _, _) = setup();
    let a = run(&mut s, "layer.newShape", json!({"kind": "rect"}))["layer"].as_u64().unwrap();
    let b = run(&mut s, "layer.newShape", json!({"kind": "rect", "name": "B"}))["layer"].as_u64().unwrap();
    run(&mut s, "swatch.new", json!({"name": "Navy", "color": "#203060"}));
    let (rect, colour) = shape_fill(&s, a);
    run(&mut s, "swatch.link", json!({"layer": a, "prop": colour.uid, "swatch": "Navy"}));
    run(&mut s, "prop.select", json!({"layer": a, "prop": rect}));
    assert_eq!(run(&mut s, "edit.copy", json!({}))["contents"], json!(1));
    run(&mut s, "swatch.deletePalette", json!({"palette": "Palette"}));
    assert!(s.project.swatches.is_empty());
    run(&mut s, "layer.select", json!({"layers": [b]}));
    run(&mut s, "edit.paste", json!({}));
    let (_, pr) = shape_fill(&s, b);
    assert_eq!(pr.swatch, None, "no link to a swatch that is gone");
    let effectcraft_project::Value::Color(c) = pr.value else { panic!("not a colour: {:?}", pr.value) };
    assert!(close(rgb(c), NAVY), "the colour stays the copied one: {c:?}");
}

#[test]
fn reverting_keeps_copied_links_to_the_swatches_the_project_still_has() {
    let (mut s, _, l) = setup();
    let navy = run(&mut s, "swatch.new", json!({"name": "Navy", "color": "#203060"}))["id"].as_u64().unwrap();
    run(&mut s, "swatch.link", json!({"layer": l, "path": FILL, "swatch": "Navy"}));
    let dir = tempfile::tempdir().unwrap();
    run(&mut s, "file.saveAs", json!({"path": dir.path().join("swatches.ecproj").to_string_lossy()}));
    // A swatch made after the save, linked by a second Fill.
    let teal = run(&mut s, "swatch.new", json!({"name": "Teal", "color": "#20b0a0"}))["id"].as_u64().unwrap();
    let second = run(&mut s, "effect.apply", json!({"layers": [l], "effect": "ec.generate.fill"}))["effects"][0].as_u64().unwrap();
    let prop = fx_fill(&s, l, second).0.uid;
    run(&mut s, "swatch.link", json!({"layer": l, "prop": prop, "swatch": "Teal"}));
    s.state.selected_props = vec![(LayerId(l), first_effect(&s, l)), (LayerId(l), second)];
    run(&mut s, "edit.copy", json!({}));

    run(&mut s, "file.revert", json!({}));
    let sand = run(&mut s, "swatch.new", json!({"name": "Sand", "color": "#c0a040"}))["id"].as_u64().unwrap();
    assert_eq!(sand, teal, "the new swatch reused the discarded id");
    let pasted = run(&mut s, "effect.paste", json!({"layers": [l]}));
    let (pr, colour) = fx_fill(&s, l, pasted["effects"][0].as_u64().unwrap());
    assert_eq!(pr.swatch, Some(navy), "Navy is still in the project");
    assert!(close(colour, NAVY));
    let (pr, colour) = fx_fill(&s, l, pasted["effects"][1].as_u64().unwrap());
    assert_eq!(pr.swatch, None, "Teal went with the revert");
    assert!(close(colour, TEAL), "the colour stays the copied one, not Sand: {colour:?}");
}
