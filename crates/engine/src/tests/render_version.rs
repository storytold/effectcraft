//! Version Number: an item whose Output To ends in `_r[versionNumber]` writes a new file on every
//! render, and no file that is already there is written over because of the automatic number.
//!
//! Every test saves its project in a fresh folder first ([`Fixture`]), so no test lists or writes
//! the folder an unsaved project renders into.

use std::path::{Path, PathBuf};

use effectcraft_project::output_version::{NO_SEQUENCES, NOT_WITH_NAME_SETTINGS, TOKEN_PLACE, VERSION_TOKEN, split};
use effectcraft_project::render_queue::RenderStatus;
use serde_json::{Value, json};

use super::render_overwrite::Fixture;
use crate::Session;

const AUTOMATIC: &str = "[compName]_r[versionNumber].[fileExtension]";
const EARLIER: &[u8] = b"AN EARLIER RENDER";
const MARK: &[u8] = b"MARKED AFTER IT WAS RENDERED";

/// The version number the file name of `path` ends in.
fn version(path: &Value) -> Option<u32> {
    let stem = Path::new(path.as_str()?).file_stem()?.to_str()?;
    split(stem).1.map(|ending| ending.number)
}

fn path_of(value: &Value) -> PathBuf {
    PathBuf::from(value.as_str().unwrap_or_else(|| panic!("no path: {value}")))
}

/// The names in the fixture's folder, sorted.
fn names(f: &Fixture) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(&f.dir).unwrap().map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    names
}

fn template(item: &Value) -> &str {
    item["output"]["output"].as_str().unwrap()
}

fn render(f: &mut Fixture) -> crate::Result<Value> {
    f.s.execute("renderQueue.render", json!({"wait": true}))
}

#[test]
fn each_render_takes_the_next_free_version() {
    let mut f = Fixture::new("version-next");
    f.comp("Comp");
    f.write("Comp.mp4", EARLIER);
    let item = f.s.execute("renderQueue.add", json!({"output": AUTOMATIC})).unwrap();
    let id = item["item"].clone();
    // the plain file counts as version 1
    assert_eq!(path_of(&item["outputPath"]), f.path("Comp_r2.mp4"));
    let done = render(&mut f).unwrap();
    let first = done["items"][0]["last_output"].clone();
    assert_eq!(path_of(&first), f.path("Comp_r2.mp4"), "{done}");
    assert_eq!(f.exported(), [first.as_str().unwrap()], "the file the result names is the file that was written");
    assert_eq!(f.read("Comp.mp4"), EARLIER, "the plain file is as it was");
    // what the next render would write is another, higher version
    assert!(version(&done["items"][0]["outputPath"]) > version(&first), "{done}");
    assert_eq!(done["items"][0]["versionNumber"], json!(version(&done["items"][0]["outputPath"])), "{done}");

    // the same item again: a new file, and the first render stays
    f.write("Comp_r2.mp4", MARK);
    f.s.execute("renderQueue.setRender", json!({"item": id, "render": true})).unwrap();
    let again = render(&mut f).unwrap();
    let second = again["items"][0]["last_output"].clone();
    assert!(version(&second) > version(&first), "{again}");
    assert!(path_of(&second).is_file(), "{again}");
    assert_eq!(f.read("Comp_r2.mp4"), MARK, "the first render was not written over");
}

/// Rule 5: a composition whose own name ends in a version ending keeps one ending, in its own
/// letter (`Intro_v3`, not `Intro_v2_r1`).
#[test]
fn a_composition_named_with_a_version_keeps_one_ending() {
    let mut f = Fixture::new("version-own-ending");
    f.comp("Intro_v2");
    f.s.execute("renderQueue.add", json!({"output": AUTOMATIC})).unwrap();
    let done = render(&mut f).unwrap();
    assert_eq!(path_of(&done["items"][0]["last_output"]), f.path("Intro_v3.mp4"), "{done}");
    assert!(f.path("Intro_v3.mp4").is_file());
}

/// Rule 7: the count can miss a name (here one written in another Unicode form, which some file
/// systems take for the same file). The file under that name is still not written over.
#[test]
fn a_file_the_count_misses_is_not_written_over() {
    let mut f = Fixture::new("version-missed");
    // the composition is named with one composed letter, the file with the letter and its accent
    f.comp("\u{e9}");
    f.write("e\u{301}_r1.mp4", EARLIER);
    f.s.execute("renderQueue.add", json!({"output": AUTOMATIC})).unwrap();
    let done = render(&mut f).unwrap();
    let written = &done["items"][0]["last_output"];
    assert!(version(written).is_some() && path_of(written).is_file(), "{done}");
    assert_eq!(f.read("e\u{301}_r1.mp4"), EARLIER, "{done}");
}

#[test]
fn a_version_token_in_a_bad_place_fails_before_anything_is_written() {
    // (Output To, more parameters of the item, a setting to switch on, the reason)
    let cases = [
        ("[versionNumber]_[compName].[fileExtension]", json!({}), None, TOKEN_PLACE),
        ("[compName]_r[versionNumber]_r[versionNumber].[fileExtension]", json!({}), None, TOKEN_PLACE),
        ("out_r[versionNumber]/[compName].[fileExtension]", json!({}), None, TOKEN_PLACE),
        ("[compName][versionNumber].[fileExtension]", json!({}), None, TOKEN_PLACE),
        (AUTOMATIC, json!({"format": "png"}), None, NO_SEQUENCES),
        (AUTOMATIC, json!({}), Some(json!({"export.appendBitsToName": true})), NOT_WITH_NAME_SETTINGS),
        // five frames at this bitrate are more than one megabyte: the movie would be cut in parts
        (AUTOMATIC, json!({"bitrate": 500_000}), Some(json!({"export.segmentMovies": true, "export.segmentMovieMb": 1})), NOT_WITH_NAME_SETTINGS),
    ];
    for (n, (output, more, setting, reason)) in cases.into_iter().enumerate() {
        let mut f = Fixture::new(&format!("version-bad-place-{n}"));
        f.comp("Comp");
        if let Some(values) = setting {
            f.s.execute("prefs.set", json!({"values": values})).unwrap();
        }
        let mut params = more;
        params["output"] = json!(output);
        f.s.execute("renderQueue.add", params).unwrap();
        let before = names(&f);
        let error = render(&mut f).unwrap_err().to_string();
        assert!(error.contains(reason), "{output}: {error}");
        let RenderStatus::Failed(why) = &f.s.project.render_queue[0].status else { panic!("{output}: {:?}", f.s.project.render_queue[0].status) };
        assert_eq!(why, reason, "{output}");
        assert!(f.exported().is_empty(), "{output}: the exporter was not started");
        assert_eq!(names(&f), before, "{output}: the folder holds no new file");
    }
}

#[test]
fn version_number_can_be_set_typed_and_removed() {
    let mut f = Fixture::new("version-commands");
    f.comp("Comp");
    let added = f.s.execute("renderQueue.add", json!({})).unwrap();
    let id = added["item"].clone();
    let first = template(&added).to_string();
    let picked = f.text("Comp_r3.mp4");
    let wanted = f.path("Comp_r[versionNumber].mp4");
    assert_eq!((&added["versionNumber"], &added["versionAutomatic"]), (&Value::Null, &json!(false)), "{added}");
    let mut set = |params: Value| {
        let mut params = params;
        params["item"] = id.clone();
        f.s.execute("renderQueue.setOutput", params).unwrap()
    };

    // automatic: the token ends the name, and the item says which number the next render writes
    let on = set(json!({"versionNumber": true}));
    assert_eq!(template(&on), AUTOMATIC);
    assert_eq!(on["versionAutomatic"], json!(true), "{on}");
    assert!(version(&on["outputPath"]).is_some(), "{on}");
    assert_eq!(on["versionNumber"], json!(version(&on["outputPath"])), "{on}");

    // a typed number is plain text in the name
    let typed = set(json!({"versionNumber": 5}));
    assert_eq!(template(&typed), "[compName]_r5.[fileExtension]");
    assert_eq!((&typed["versionNumber"], &typed["versionAutomatic"]), (&json!(5), &json!(false)), "{typed}");
    assert_eq!(version(&typed["outputPath"]), Some(5), "{typed}");

    // off gives back the name it had
    let off = set(json!({"versionNumber": false}));
    assert_eq!(template(&off), first);
    assert_eq!((&off["versionNumber"], &off["versionAutomatic"]), (&Value::Null, &json!(false)), "{off}");

    // a name in a folder: the ending goes on the file name
    let in_folder = set(json!({"path": "out/[compName].[fileExtension]", "versionNumber": true}));
    assert_eq!(template(&in_folder), "out/[compName]_r[versionNumber].[fileExtension]");

    // a name that has an ending: the number is replaced and the letter kept
    set(json!({"path": "G08_v2.[fileExtension]"}));
    let replaced = set(json!({"versionNumber": 5}));
    assert_eq!(template(&replaced), "G08_v5.[fileExtension]");
    let automatic = set(json!({"versionNumber": true}));
    assert_eq!(template(&automatic), "G08_v[versionNumber].[fileExtension]");
    assert_eq!(automatic["versionAutomatic"], json!(true));

    // a picked file that carries a number, while the item is on automatic: one ending, the token
    let kept = set(json!({"path": picked, "versionNumber": true}));
    assert_eq!(path_of(&kept["output"]["output"]), wanted);
    assert_eq!(template(&kept).matches(VERSION_TOKEN).count(), 1);
    assert_eq!(kept["versionAutomatic"], json!(true));
}

/// A typed number names one file. A second item of the composition with that number would step
/// aside with `_1` after the number (`Comp_r5_1`, which is no version): it is refused, and
/// nothing is added.
#[test]
fn a_typed_number_another_item_holds_is_refused() {
    let mut f = Fixture::new("version-typed-held");
    f.comp("Comp");
    let first = f.s.execute("renderQueue.add", json!({"versionNumber": 5})).unwrap();
    assert_eq!(version(&first["outputPath"]), Some(5), "{first}");
    let queue = f.s.project.render_queue.clone();
    let error = f.s.execute("renderQueue.add", json!({"versionNumber": 5})).map(|v| v.to_string()).unwrap_or_else(|e| e.to_string());
    assert!(error.contains("choose another number") && error.contains("Comp_r5"), "{error}");
    assert_eq!(f.s.project.render_queue, queue, "nothing was added");
    // another number is free
    let other = f.s.execute("renderQueue.add", json!({"versionNumber": 6})).unwrap();
    assert_eq!(version(&other["outputPath"]), Some(6), "{other}");
}

#[test]
fn bad_version_numbers_and_sequences_are_refused() {
    let mut f = Fixture::new("version-refused");
    f.comp("Comp");
    let id = f.s.execute("renderQueue.add", json!({})).unwrap()["item"].clone();
    let queue = f.s.project.render_queue.clone();
    for bad in [json!(0), json!(10_000), json!(-1), json!(1.5), json!("x"), json!([2])] {
        let error = f.s.execute("renderQueue.setOutput", json!({"item": id, "versionNumber": bad})).unwrap_err().to_string();
        assert!(error.contains("versionNumber"), "{bad}: {error}");
        f.s.execute("renderQueue.add", json!({"versionNumber": bad})).unwrap_err();
        assert_eq!(f.s.project.render_queue, queue, "{bad}: nothing changed and nothing was added");
    }
    // an image sequence numbers its own files
    for on in [json!(true), json!(3)] {
        let error = f.s.execute("renderQueue.add", json!({"format": "png", "versionNumber": on})).unwrap_err().to_string();
        assert!(error.contains(NO_SEQUENCES), "{error}");
        assert_eq!(f.s.project.render_queue, queue, "nothing was added");
    }
    f.s.execute("renderQueue.setOutputModule", json!({"item": id, "format": "png"})).unwrap();
    let sequence = f.s.project.render_queue.clone();
    let error = f.s.execute("renderQueue.setOutput", json!({"item": id, "versionNumber": true})).unwrap_err().to_string();
    assert!(error.contains(NO_SEQUENCES), "{error}");
    assert_eq!(f.s.project.render_queue, sequence, "the sequence item is as it was");
}

/// A sequence item that holds the token (added with it, as in the bad-place test) takes it out
/// with `versionNumber: false`, as a change to a sequence format does, and then renders.
#[test]
fn version_number_off_takes_the_token_out_of_a_sequence() {
    let mut f = Fixture::new("version-sequence-off");
    f.comp("Comp");
    let id = f.s.execute("renderQueue.add", json!({"output": AUTOMATIC, "format": "png"})).unwrap()["item"].clone();
    assert!(f.s.project.render_queue[0].output.output.contains(VERSION_TOKEN));
    let item = f.s.execute("renderQueue.setOutput", json!({"item": id, "versionNumber": false})).unwrap();
    let output = &f.s.project.render_queue[0].output.output;
    assert!(!output.contains(VERSION_TOKEN), "{item}");
    assert!(output.contains('#'), "the sequence still numbers its frames: {output}");
    render(&mut f).unwrap();
}

/// A failed render takes its movie away but can leave its render log: the next render takes
/// another version, so the earlier log is not written over.
#[test]
fn a_render_log_left_behind_keeps_its_version() {
    let mut f = Fixture::new("version-log");
    f.comp("Comp");
    f.write("Comp_r1_RenderLog.txt", EARLIER);
    let item = f.s.execute("renderQueue.add", json!({"output": AUTOMATIC})).unwrap();
    assert_eq!(path_of(&item["outputPath"]), f.path("Comp_r2.mp4"), "{item}");
}

/// The automatic number is kept in the Output To text the project already stores: it comes back
/// when the project is opened again, and the saved item has no key an item without it lacks.
#[test]
fn the_version_number_survives_save_and_reopen() {
    fn keys(value: &Value, at: &str, into: &mut Vec<String>) {
        match value {
            Value::Object(map) => {
                for (key, inner) in map {
                    let path = format!("{at}/{key}");
                    keys(inner, &path, into);
                    into.push(path);
                }
            }
            Value::Array(list) => list.iter().for_each(|inner| keys(inner, &format!("{at}/[]"), into)),
            _ => {}
        }
    }
    let mut f = Fixture::new("version-reopen");
    f.comp("Comp");
    f.s.execute("renderQueue.add", json!({"output": "plain.[fileExtension]"})).unwrap();
    f.s.execute("renderQueue.add", json!({"output": "numbered.[fileExtension]"})).unwrap();
    f.s.execute("renderQueue.setOutput", json!({"index": 2, "versionNumber": true})).unwrap();
    let file = f.text("Project.ecproj");
    f.s.execute("file.save", json!({"path": file})).unwrap();

    let saved: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    let items = saved["render_queue"].as_array().unwrap_or_else(|| panic!("no queue in the saved project"));
    let (mut plain, mut numbered) = (Vec::new(), Vec::new());
    keys(&items[0], "", &mut plain);
    keys(&items[1], "", &mut numbered);
    assert_eq!(numbered, plain, "the saved item has the keys of an item without a version number");
    assert!(items[1]["output"]["output"].as_str().unwrap().contains(VERSION_TOKEN), "{}", items[1]);

    let mut opened = Session::default();
    opened.execute("file.open", json!({"path": file})).unwrap();
    let list = opened.execute("renderQueue.list", json!({})).unwrap();
    assert_eq!(list["items"][0]["versionAutomatic"], json!(false), "{list}");
    assert_eq!(list["items"][1]["versionAutomatic"], json!(true), "{list}");
    assert!(version(&list["items"][1]["outputPath"]).is_some(), "{list}");
}

#[test]
fn the_setting_versions_new_queue_items() {
    let mut f = Fixture::new("version-setting");
    f.comp("Comp");
    f.s.execute("prefs.set", json!({"key": "export.versionNumber", "value": true})).unwrap();

    let first = f.s.execute("renderQueue.add", json!({})).unwrap();
    assert!(template(&first).contains(VERSION_TOKEN), "{first}");
    assert!(version(&first["outputPath"]).is_some(), "{first}");
    assert_eq!(first["versionAutomatic"], json!(true));

    // a name the command gives is used as it is; a sequence and `false` get no version
    let named = f.s.execute("renderQueue.add", json!({"output": "named.[fileExtension]"})).unwrap();
    assert_eq!(template(&named), "named.[fileExtension]");
    assert_eq!(version(&named["outputPath"]), None, "{named}");
    let sequence = f.s.execute("renderQueue.add", json!({"format": "png"})).unwrap();
    assert!(!template(&sequence).contains(VERSION_TOKEN), "{sequence}");
    let off = f.s.execute("renderQueue.add", json!({"versionNumber": false})).unwrap();
    assert!(!template(&off).contains(VERSION_TOKEN), "{off}");
    assert_eq!(version(&off["outputPath"]), None, "{off}");
    for item in [&named, &sequence, &off] {
        f.s.execute("renderQueue.remove", json!({"item": item["item"]})).unwrap();
    }

    // a second item of the same composition: another file, also with a version ending, and one
    // render writes both
    let second = f.s.execute("renderQueue.add", json!({})).unwrap();
    assert!(version(&second["outputPath"]).is_some(), "{second}");
    assert_ne!(second["outputPath"], first["outputPath"]);
    render(&mut f).unwrap();
    assert!(path_of(&first["outputPath"]).is_file() && path_of(&second["outputPath"]).is_file(), "{:?}", names(&f));
    assert!(f.s.project.render_queue.iter().all(|item| item.status == RenderStatus::Done));

    // changed to an image sequence, an automatic item loses the token instead of failing later
    let changed = f.s.execute("renderQueue.setOutputModule", json!({"item": first["item"], "format": "png"})).unwrap();
    assert!(!template(&changed).contains(VERSION_TOKEN), "{changed}");
    assert_eq!(changed["versionAutomatic"], json!(false));
}

/// Composition ▸ Add Output Module on an item that uses Version Number: the second module's name
/// still ends in the version number, so the item renders and both files get one version.
#[test]
fn an_added_output_module_keeps_the_version_number_at_the_end() {
    let mut f = Fixture::new("version-second-module");
    f.comp("Comp");
    let item = f.s.execute("renderQueue.add", json!({"output": AUTOMATIC})).unwrap();
    f.s.execute("render.addOutputModule", json!({"item": item["item"]})).unwrap();
    let second = f.s.project.render_queue[0].extra_outputs[0].output.clone();
    assert!(second.contains(VERSION_TOKEN) && second != AUTOMATIC, "the second module has its own versioned name: {second}");
    let done = render(&mut f).unwrap_or_else(|e| panic!("{second}: {e}"));
    assert_eq!(f.exported().len(), 2, "{done}");
    for path in f.exported() {
        assert!(version(&json!(path)).is_some(), "each file ends in a version number: {path}");
    }
}

/// With Use Storage Overflow and a storage hook, a full output volume sends the file to an
/// overflow folder. A version that is there is taken too, so a render the hook moves does not
/// land on an earlier one that was moved.
#[test]
fn a_version_in_a_storage_overflow_folder_is_taken() {
    let mut f = Fixture::new("version-overflow");
    f.comp("Comp");
    super::render_overwrite::with_overflow(&mut f);
    f.write("overflow/Comp_r1.mp4", EARLIER);
    let item = f.s.execute("renderQueue.add", json!({"output": AUTOMATIC, "storageOverflow": true})).unwrap();
    assert_eq!(path_of(&item["outputPath"]), f.path("Comp_r2.mp4"), "{item}");
    let done = render(&mut f).unwrap();
    assert_eq!(path_of(&done["items"][0]["last_output"]), f.path("Comp_r2.mp4"), "{done}");
    assert_eq!(f.read("overflow/Comp_r1.mp4"), EARLIER);
}

/// An exporter that hands its files on instead of writing them (the web app, whose renders
/// become downloads): the paths it was given, in order.
#[derive(Default)]
struct Downloads(std::sync::Mutex<Vec<String>>);

impl crate::Exporter for Downloads {
    fn formats(&self) -> Vec<effectcraft_project::render_queue::OutputFormat> {
        effectcraft_project::render_queue::OutputFormat::ALL.to_vec()
    }
    fn writes_files(&self) -> bool {
        false
    }
    fn export(&self, job: &crate::ExportJob, _: &mut dyn FnMut(u64, u64) -> bool) -> Result<crate::ExportResult, String> {
        self.0.lock().unwrap().push(job.path.to_string());
        Ok(crate::ExportResult { path: job.path.to_string(), ..Default::default() })
    }
}

/// [`Downloads`] as the fixture's exporter.
fn downloads(f: &mut Fixture) -> std::sync::Arc<Downloads> {
    let downloads = std::sync::Arc::new(Downloads::default());
    f.s.exporter = Some(downloads.clone());
    downloads
}

/// Renders that are not files ([`Downloads`]): there is no folder to count versions in, so each
/// render of an item takes a number above the one it took last time, and two renders do not get
/// one name.
#[test]
fn renders_that_are_not_files_still_take_new_versions() {
    let mut f = Fixture::new("version-downloads");
    f.comp("Comp");
    let downloads = downloads(&mut f);
    let id = f.s.execute("renderQueue.add", json!({"output": AUTOMATIC})).unwrap()["item"].clone();
    let first = render(&mut f).unwrap()["items"][0]["last_output"].clone();
    f.s.execute("renderQueue.setRender", json!({"item": id, "render": true})).unwrap();
    let second = render(&mut f).unwrap()["items"][0]["last_output"].clone();
    assert!(version(&first).is_some() && version(&second) > version(&first), "{first} then {second}");
    assert_eq!(*downloads.0.lock().unwrap(), [first.as_str().unwrap(), second.as_str().unwrap()]);
}

/// Renders that are not files ([`Downloads`]) of an item with two output modules: the second
/// module's name is not the item's last output, and it still takes a new number on each render,
/// so no download is handed the name of an earlier one.
#[test]
fn every_output_module_of_renders_that_are_not_files_takes_a_new_version() {
    let mut f = Fixture::new("version-downloads-modules");
    f.comp("Comp");
    let downloads = downloads(&mut f);
    let id = f.s.execute("renderQueue.add", json!({"output": AUTOMATIC})).unwrap()["item"].clone();
    f.s.execute("render.addOutputModule", json!({"item": id})).unwrap();
    render(&mut f).unwrap();
    f.s.execute("renderQueue.setRender", json!({"item": id, "render": true})).unwrap();
    render(&mut f).unwrap();
    let handed = downloads.0.lock().unwrap().clone();
    assert_eq!(handed.len(), 4, "two renders of two modules: {handed:?}");
    let mut unique = handed.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(unique.len(), handed.len(), "a later render reused a name: {handed:?}");
}

/// [`Downloads`] whose second export fails, once: a later output module that fails after the
/// first one's file was handed on.
#[derive(Default)]
struct SecondFails {
    handed: std::sync::Mutex<Vec<String>>,
    calls: std::sync::atomic::AtomicUsize,
}

impl crate::Exporter for SecondFails {
    fn formats(&self) -> Vec<effectcraft_project::render_queue::OutputFormat> {
        effectcraft_project::render_queue::OutputFormat::ALL.to_vec()
    }
    fn writes_files(&self) -> bool {
        false
    }
    fn export(&self, job: &crate::ExportJob, _: &mut dyn FnMut(u64, u64) -> bool) -> Result<crate::ExportResult, String> {
        if self.calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed) == 1 {
            return Err("the second output module failed".into());
        }
        self.handed.lock().unwrap().push(job.path.to_string());
        Ok(crate::ExportResult { path: job.path.to_string(), ..Default::default() })
    }
}

/// Renders that are not files ([`Downloads`]) of an item whose second output module fails: the
/// first module's file was already handed on, so the retry does not hand on another file under its
/// name.
#[test]
fn a_render_that_fails_after_handing_on_a_file_keeps_that_name_taken() {
    let mut f = Fixture::new("version-downloads-failed-module");
    f.comp("Comp");
    let exporter = std::sync::Arc::new(SecondFails::default());
    f.s.exporter = Some(exporter.clone());
    let id = f.s.execute("renderQueue.add", json!({"output": AUTOMATIC})).unwrap()["item"].clone();
    f.s.execute("render.addOutputModule", json!({"item": id})).unwrap();
    let _ = render(&mut f);
    assert!(matches!(f.s.project.render_queue[0].status, RenderStatus::Failed(_)), "{:?}", f.s.project.render_queue[0].status);
    assert_eq!(exporter.handed.lock().unwrap().len(), 1, "the first module's file was handed on before the second failed");
    f.s.execute("renderQueue.setRender", json!({"item": id, "render": true})).unwrap();
    render(&mut f).unwrap();
    let handed = exporter.handed.lock().unwrap().clone();
    assert_eq!(handed.len(), 3, "a failed render, then one of two modules: {handed:?}");
    let mut unique = handed.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(unique.len(), handed.len(), "the retry reused the name of a file the failed render handed on: {handed:?}");
}

/// Output To chosen for several selected items at once (`versionNumber: "keep"`, as the panel's
/// menu sends it): each item keeps its own automatic number or none, whichever row the choice
/// came from, and an image sequence among them is not a reason to refuse the change.
#[test]
fn a_template_for_several_items_keeps_each_ones_version_number() {
    let mut f = Fixture::new("version-keep");
    let add = |f: &mut Fixture, comp: &str, params: Value| {
        f.comp(comp);
        f.s.execute("renderQueue.add", params).unwrap()["item"].clone()
    };
    let automatic = add(&mut f, "A", json!({"output": AUTOMATIC}));
    let plain = add(&mut f, "B", json!({}));
    let sequence = add(&mut f, "C", json!({"format": "png"}));
    let done =
        f.s.execute("renderQueue.setOutput", json!({"items": [automatic, plain, sequence], "path": "[compName]_out.[fileExtension]", "versionNumber": "keep"}))
            .unwrap();
    let outputs: Vec<String> = f.s.project.render_queue.iter().map(|item| item.output.output.clone()).collect();
    assert_eq!(outputs[0], "[compName]_out_r[versionNumber].[fileExtension]", "{done}");
    assert!(outputs[1].starts_with("[compName]_out") && !outputs[1].contains(VERSION_TOKEN), "{outputs:?}");
    assert!(outputs[2].starts_with("[compName]_out") && !outputs[2].contains(VERSION_TOKEN), "{outputs:?}");
    // `keep` alone changes nothing to keep
    f.s.execute("renderQueue.setOutput", json!({"item": plain, "versionNumber": "keep"})).unwrap_err();
}

/// Writes each file it is given, then waits at its `hold`th call until the test lets it go, so
/// the test can look at the queue while a render is running.
struct Holding {
    hold: usize,
    paths: std::sync::Mutex<Vec<String>>,
    reached: std::sync::mpsc::Sender<()>,
    release: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
}

impl crate::Exporter for Holding {
    fn formats(&self) -> Vec<effectcraft_project::render_queue::OutputFormat> {
        effectcraft_project::render_queue::OutputFormat::ALL.to_vec()
    }
    fn export(&self, job: &crate::ExportJob, _: &mut dyn FnMut(u64, u64) -> bool) -> Result<crate::ExportResult, String> {
        std::fs::write(job.path, b"rendering").map_err(|e| e.to_string())?;
        let calls = {
            let mut paths = self.paths.lock().unwrap();
            paths.push(job.path.to_string());
            paths.len()
        };
        if calls == self.hold {
            self.reached.send(()).map_err(|e| e.to_string())?;
            self.release.lock().unwrap().recv_timeout(std::time::Duration::from_secs(60)).map_err(|e| e.to_string())?;
        }
        Ok(crate::ExportResult { path: job.path.to_string(), ..Default::default() })
    }
}

/// While a render runs, its items name the files that render writes, for every output module,
/// although those files are already in the folder. An item of the same run that has ended names
/// the file its next render writes.
#[test]
fn an_item_that_renders_names_the_files_it_writes() {
    let mut f = Fixture::new("version-running");
    f.comp("A");
    f.s.execute("renderQueue.add", json!({"output": AUTOMATIC})).unwrap();
    f.comp("B");
    let b = f.s.execute("renderQueue.add", json!({"output": AUTOMATIC, "log": "plusSettings"})).unwrap()["item"].clone();
    f.s.execute("render.addOutputModule", json!({"item": b})).unwrap();
    let (reached, at_hold) = std::sync::mpsc::channel();
    let (let_go, release) = std::sync::mpsc::channel();
    // A, then both modules of B
    let exporter = std::sync::Arc::new(Holding { hold: 3, paths: Default::default(), reached, release: release.into() });
    f.s.exporter = Some(exporter.clone());
    f.s.execute("renderQueue.render", json!({"wait": false})).unwrap();
    at_hold.recv_timeout(std::time::Duration::from_secs(60)).unwrap();
    f.s.poll_render();
    let list = f.s.execute("renderQueue.list", json!({})).unwrap();
    let written = exporter.paths.lock().unwrap().clone();
    let_go.send(()).unwrap();

    let running = &list["items"][1];
    assert_eq!(running["outputPath"].as_str(), Some(written[1].as_str()), "{list}");
    assert_eq!(running["extraOutputs"][0]["outputPath"].as_str(), Some(written[2].as_str()), "{list}");
    assert_eq!(running["versionNumber"], json!(version(&json!(written[1]))), "{list}");
    let log = effectcraft_project::render_queue::log_path(&written[1]);
    assert_eq!(running["logPath"].as_str(), Some(log.as_str()), "{list}");
    assert!(version(&list["items"][0]["outputPath"]) > version(&json!(written[0])), "the ended item names its next file: {list}");

    for _ in 0..6000 {
        f.s.poll_render();
        if f.s.render_job.is_none() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let after = f.s.execute("renderQueue.list", json!({})).unwrap();
    assert!(version(&after["items"][1]["outputPath"]) > version(&json!(written[1])), "{after}");
}

/// A composition added again after it has rendered continues the numbering: the finished item
/// does not hold its next number, so the new one does not start a second series (`Comp_1_r1`).
#[test]
fn a_composition_added_again_after_rendering_takes_the_next_number() {
    let mut f = Fixture::new("version-add-again");
    f.comp("Comp");
    let first = f.s.execute("renderQueue.add", json!({"versionNumber": true})).unwrap();
    let written = render(&mut f).unwrap()["items"][0]["last_output"].clone();
    let second = f.s.execute("renderQueue.add", json!({"versionNumber": true})).unwrap();
    assert_eq!(template(&second), template(&first), "{second}");
    let next = render(&mut f).unwrap()["items"][0]["last_output"].clone();
    assert!(version(&next) > version(&written), "{written} then {next}");
}

/// Version Number for several selected items passes over the image sequences among them; a
/// selection of only sequences is refused.
#[test]
fn version_number_for_a_selection_passes_over_image_sequences() {
    let mut f = Fixture::new("version-selection");
    f.comp("A");
    let movie = f.s.execute("renderQueue.add", json!({})).unwrap()["item"].clone();
    f.comp("B");
    let sequence = f.s.execute("renderQueue.add", json!({"format": "png"})).unwrap()["item"].clone();
    let unchanged = f.s.project.render_queue[1].output.output.clone();
    for on in [json!(true), json!(4), json!(false)] {
        f.s.execute("renderQueue.setOutput", json!({"items": [movie, sequence], "versionNumber": on})).unwrap();
        let queue = &f.s.project.render_queue;
        assert_eq!(queue[1].output.output, unchanged, "{on}");
        let list = f.s.execute("renderQueue.list", json!({})).unwrap();
        assert_eq!(list["items"][0]["versionNumber"].is_null(), on == json!(false), "{on}: {list}");
    }
    let queue = f.s.project.render_queue.clone();
    let error = f.s.execute("renderQueue.setOutput", json!({"items": [sequence], "versionNumber": true})).unwrap_err().to_string();
    assert!(error.contains(NO_SEQUENCES), "{error}");
    assert_eq!(f.s.project.render_queue, queue);
}

/// Items on the automatic number that render together take different numbers: two finished
/// items of one composition ticked again, and a duplicated item.
#[test]
fn automatic_items_rendered_together_take_different_numbers() {
    let mut f = Fixture::new("version-together");
    f.comp("Comp");
    let mut ids = Vec::new();
    for _ in 0..2 {
        ids.push(f.s.execute("renderQueue.add", json!({"versionNumber": true})).unwrap()["item"].clone());
        render(&mut f).unwrap();
    }
    for id in &ids {
        f.s.execute("renderQueue.setRender", json!({"item": id, "render": true})).unwrap();
    }
    f.s.execute("renderQueue.duplicate", json!({"item": ids[0]})).unwrap();
    render(&mut f).unwrap();
    let written = f.exported();
    let mut unique = written.clone();
    unique.sort();
    unique.dedup();
    assert_eq!((written.len(), unique.len()), (5, 5), "{written:?}");
    let numbers: Vec<_> = written.iter().map(|path| version(&json!(path))).collect();
    assert!(numbers.is_sorted_by(|a, b| a < b), "one series, in queue order: {written:?}");
}

/// An automatic item passes over a name that another item of the same render has as plain text,
/// also one later in the queue.
#[test]
fn an_automatic_number_passes_over_a_typed_one_in_the_same_render() {
    let mut f = Fixture::new("version-beside-typed");
    f.comp("Comp");
    let first = f.s.execute("renderQueue.add", json!({"versionNumber": true})).unwrap()["item"].clone();
    render(&mut f).unwrap();
    // the finished item holds no name, so the typed one is taken: the number it would use next
    f.s.execute("renderQueue.add", json!({"versionNumber": 2})).unwrap();
    f.s.execute("renderQueue.setRender", json!({"item": first, "render": true})).unwrap();
    render(&mut f).unwrap();
    let numbers: Vec<_> = f.exported().iter().map(|path| version(&json!(path))).collect();
    assert_eq!(numbers.len(), 3, "{:?}", f.exported());
    // in queue order: the automatic item first, above the typed one behind it
    assert!(numbers[1] > numbers[2], "{:?}", f.exported());
}

/// A host whose read policy leaves out one folder, as a confined automation session does.
struct Closed(PathBuf);

impl crate::Services for Closed {
    fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
        crate::FsServices.read_file(path)
    }
    fn write_file(&self, path: &str, data: &[u8]) -> std::io::Result<()> {
        crate::FsServices.write_file(path, data)
    }
    fn allows(&self, path: &str) -> bool {
        !Path::new(path).starts_with(&self.0)
    }
    fn exists(&self, path: &str) -> bool {
        self.allows(path) && crate::FsServices.exists(path)
    }
}

/// A folder that may not be read is not listed for a number: the item says none, and its render
/// fails with the reason before anything is written.
#[test]
fn a_folder_that_may_not_be_read_gives_no_version_number() {
    let mut f = Fixture::new("version-closed");
    f.comp("Comp");
    std::fs::create_dir_all(f.path("closed")).unwrap();
    f.write("closed/Comp_r41.mp4", EARLIER);
    f.s.services = std::sync::Arc::new(Closed(f.path("closed")));
    let output = f.text("closed/[compName]_r[versionNumber].[fileExtension]");
    let item = f.s.execute("renderQueue.add", json!({"output": output})).unwrap();
    assert_eq!(item["versionNumber"], Value::Null, "{item}");
    assert!(!item.to_string().contains("r42"), "{item}");
    let error = render(&mut f).unwrap_err().to_string();
    assert!(error.contains("may be read"), "{error}");
    assert!(f.exported().is_empty());
}

/// [`Holding`] that reports a frame after its wait, where a pause takes effect.
struct Pausable {
    paths: std::sync::Mutex<Vec<String>>,
    reached: std::sync::mpsc::Sender<()>,
    release: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
}

impl crate::Exporter for Pausable {
    fn formats(&self) -> Vec<effectcraft_project::render_queue::OutputFormat> {
        effectcraft_project::render_queue::OutputFormat::ALL.to_vec()
    }
    fn export(&self, job: &crate::ExportJob, progress: &mut dyn FnMut(u64, u64) -> bool) -> Result<crate::ExportResult, String> {
        std::fs::write(job.path, b"rendering").map_err(|e| e.to_string())?;
        self.paths.lock().unwrap().push(job.path.to_string());
        self.reached.send(()).map_err(|e| e.to_string())?;
        self.release.lock().unwrap().recv_timeout(std::time::Duration::from_secs(60)).map_err(|e| e.to_string())?;
        progress(1, 2);
        Ok(crate::ExportResult { path: job.path.to_string(), ..Default::default() })
    }
}

/// The queue check names the numbered files the next render writes, and a render that is paused
/// and resumed writes those: while it is paused, its items still name them.
#[test]
fn the_check_and_a_paused_render_name_the_numbered_files() {
    let mut f = Fixture::new("version-paused");
    f.comp("Comp");
    f.write("Comp_r1.mp4", EARLIER);
    // the second one gets its own automatic number on the same name
    let first = f.s.execute("renderQueue.add", json!({"versionNumber": true})).unwrap();
    f.s.execute("renderQueue.duplicate", json!({"item": first["item"]})).unwrap();
    let check = f.s.execute("renderQueue.preflight", json!({})).unwrap();
    assert_eq!(check["ready"], true, "{check}");
    let planned: Vec<String> = check["outputs"].as_array().unwrap().iter().map(|output| output["path"].as_str().unwrap().to_string()).collect();

    let (reached, at_export) = std::sync::mpsc::channel();
    let (let_go, release) = std::sync::mpsc::channel();
    let exporter = std::sync::Arc::new(Pausable { paths: Default::default(), reached, release: release.into() });
    f.s.exporter = Some(exporter.clone());
    f.s.execute("renderQueue.render", json!({"wait": false})).unwrap();
    at_export.recv_timeout(std::time::Duration::from_secs(60)).unwrap();
    f.s.execute("renderQueue.pause", json!({})).unwrap();
    let_go.send(()).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    loop {
        let progress = f.s.execute("renderQueue.progress", json!({})).unwrap();
        if progress["stage"] == "Paused" {
            assert_eq!(progress["output"].as_str(), Some(planned[0].as_str()), "{progress}");
            break;
        }
        assert!(std::time::Instant::now() < deadline, "{progress}");
        std::thread::yield_now();
    }
    let paused = f.s.execute("renderQueue.list", json!({})).unwrap();
    for (item, path) in paused["items"].as_array().unwrap().iter().zip(&planned) {
        assert_eq!(item["outputPath"].as_str(), Some(path.as_str()), "{paused}");
        assert_eq!(item["last_outputs"][0]["path"].as_str(), Some(path.as_str()), "{paused}");
    }

    f.s.execute("renderQueue.resume", json!({})).unwrap();
    at_export.recv_timeout(std::time::Duration::from_secs(60)).unwrap();
    let_go.send(()).unwrap();
    while f.s.render_job.is_some() {
        assert!(std::time::Instant::now() < deadline);
        f.s.poll_render();
        std::thread::yield_now();
    }
    assert_eq!(*exporter.paths.lock().unwrap(), planned);
    assert_eq!(f.read("Comp_r1.mp4"), EARLIER);
}

/// With a setting that changes file names, the automatic number is refused, by the queue check
/// too, and the item is not listed under a name with the suffix.
#[test]
fn a_name_setting_leaves_the_listed_version_alone() {
    let mut f = Fixture::new("version-listed-suffix");
    f.comp("Comp");
    f.s.execute("renderQueue.add", json!({"versionNumber": true})).unwrap();
    f.s.execute("prefs.set", json!({"values": {"export.appendBitsToName": true}})).unwrap();
    let check = f.s.execute("renderQueue.preflight", json!({})).unwrap();
    assert_eq!(check["ready"], false, "{check}");
    assert_eq!(check["problems"][0]["status"], json!(RenderStatus::Failed(NOT_WITH_NAME_SETTINGS.into())), "{check}");
    let list = f.s.execute("renderQueue.list", json!({})).unwrap();
    assert_eq!(list["items"][0]["versionNumber"], json!(version(&list["items"][0]["outputPath"])), "{list}");
    assert!(version(&list["items"][0]["outputPath"]).is_some(), "{list}");
}
