//! ScriptUI: windows built by scripts are published to the session, drawn by frontends and
//! driven through the `scriptui.*` commands; dialogs block `show()` until they close; dockable
//! panels; File ▸ Scripts (installed and sample scripts).

use std::sync::Arc;

use effectcraft_engine::Session;
use effectcraft_engine::scriptui::{WidgetKind, WindowKind};
use serde_json::{Value, json};

use crate::run_code;

fn session() -> Session {
    let mut s = Session { expr: Some(Arc::new(effectcraft_expr::Expressions)), ..Default::default() };
    crate::install(&mut s);
    s.config = Some(Arc::new(effectcraft_engine::config::MemoryConfig::default()));
    s
}

fn comp_names(s: &Session) -> Vec<String> {
    s.project.items.values().filter(|i| i.as_comp().is_some()).map(|i| i.name.clone()).collect()
}

fn layer_names(s: &Session) -> Vec<String> {
    s.active_comp().map(|c| c.layers.iter().map(|l| l.name.clone()).collect()).unwrap_or_default()
}

const PALETTE: &str = r#"
var made = 0;
var w = new Window("palette", "Maker");
w.orientation = "column";
w.alignChildren = ["fill", "top"];
var name = w.add("edittext", undefined, "Box");
name.characters = 12;
var big = w.add("checkbox", undefined, "Big");
var row = w.add("group");
var make = row.add("button", undefined, "Make", { name: "make" });
var label = row.add("statictext", undefined, "none yet");
var size = w.add("slider", undefined, 50, 10, 200);
var kind = w.add("dropdownlist", undefined, ["Solid", "Null"]);
kind.selection = 0;
var echo = "";
name.onChange = function () { echo = name.text; };
make.onClick = function () {
  var c = app.project.activeItem;
  var s = big.value ? 200 : Math.round(size.value);
  if (kind.selection.index === 0) c.layers.addSolid([1, 0, 0], name.text, s, s, 1);
  else c.layers.addNull().name = name.text;
  made++;
  label.text = "made " + made;
  writeLn("made " + name.text + " " + s);
};
w.show();
"palette up"
"#;

#[test]
fn palette_controls_run_their_handlers() {
    let mut s = session();
    s.execute("comp.new", json!({"name": "Main", "width": 320, "height": 180, "duration": 2})).unwrap();
    let o = run_code(&mut s, PALETTE, "maker.jsx");
    assert!(o.error.is_none(), "{:?}", o.error);
    assert_eq!(o.result, json!("palette up"));
    assert_eq!(s.script_ui.windows.len(), 1);
    let w = s.script_ui.windows[0].clone();
    assert_eq!((w.kind, w.title.as_str(), w.script.as_str()), (WindowKind::Palette, "Maker", "maker.jsx"));
    let kinds: Vec<WidgetKind> = w.root.children.iter().map(|c| c.kind).collect();
    assert_eq!(kinds, [WidgetKind::EditText, WidgetKind::Checkbox, WidgetKind::Group, WidgetKind::Slider, WidgetKind::DropDownList]);
    // Laid out: the window has a size, the fill-aligned controls span its width.
    assert!(w.root.bounds[2] > 100.0 && w.root.bounds[3] > 100.0, "{:?}", w.root.bounds);
    let edit = &w.root.children[0];
    assert_eq!(edit.bounds[2], w.root.bounds[2] - 30.0);
    assert_eq!(w.root.children[3].value, 50.0);
    assert_eq!((w.root.children[3].min, w.root.children[3].max), (10.0, 200.0));
    assert_eq!(w.root.children[4].items, ["Solid", "Null"]);
    assert_eq!(w.root.children[4].selection, [0]);
    assert!(w.root.children[2].children[0].handlers.contains(&"onClick".to_string()));
    // Agents: list, read, click.
    let list = s.execute("scriptui.list", json!({})).unwrap();
    assert_eq!(list[0]["title"], "Maker");
    let tree = s.execute("scriptui.get", json!({"window": w.id})).unwrap();
    assert_eq!(tree["root"]["children"][2]["children"][0]["name"], "make");
    let r = s.execute("scriptui.click", json!({"widget": "make"})).unwrap();
    assert_eq!(r["output"], "made Box 50", "{r}");
    assert_eq!(layer_names(&s), ["Box"]);
    // Handlers' edits are undoable engine commands.
    assert!(s.undo());
    assert!(layer_names(&s).is_empty());
    // Set values like a user: text (onChange), checkbox, slider, list by item text.
    s.execute("scriptui.set", json!({"widget": "#1", "value": "Crate"})).unwrap();
    s.execute("scriptui.click", json!({"widget": "Big"})).unwrap();
    s.execute("scriptui.set", json!({"window": "Maker", "widget": 7, "value": "Null"})).unwrap();
    let r = s.execute("scriptui.click", json!({"widget": "make"})).unwrap();
    assert_eq!(r["output"], "made Crate 200");
    assert_eq!(layer_names(&s), ["Crate"]);
    assert!(s.active_comp().unwrap().layers[0].source == effectcraft_engine::project::LayerSource::Null);
    // The handler updated a label: the published tree follows.
    let w = s.script_ui.windows[0].clone();
    assert_eq!(w.root.children[2].children[1].text, "made 2");
    assert!(w.root.children[1].checked);
    assert_eq!(w.root.children[4].selection, [1]);
    // Errors.
    assert!(s.execute("scriptui.click", json!({"widget": "nope"})).is_err());
    assert!(s.execute("scriptui.get", json!({"window": 999_999})).is_err());
    // Closing the window ends the script host.
    s.execute("scriptui.close", json!({})).unwrap();
    assert!(s.script_ui.windows.is_empty());
    assert!(s.execute("scriptui.list", json!({})).unwrap().as_array().unwrap().is_empty());
}

const DIALOG: &str = r#"
var d = new Window("dialog", "New Comp");
d.alignChildren = "left";
var e = d.add("edittext", undefined, "Untitled");
var fps = d.add("radiobutton", undefined, "24 fps");
var fps30 = d.add("radiobutton", undefined, "30 fps");
fps.value = true;
var g = d.add("group");
g.add("button", undefined, "Cancel", { name: "cancel" });
var ok = g.add("button", undefined, "OK", { name: "ok" });
writeLn("before");
var r = d.show();
writeLn("result " + r + " " + e.text + " " + (fps30.value ? 30 : 24));
if (r === 1) app.project.items.addComp(e.text, 100, 100, 1, 1, fps30.value ? 30 : 24);
r
"#;

#[test]
fn dialogs_block_show_until_they_close() {
    let mut s = session();
    let o = run_code(&mut s, DIALOG, "dialog.jsx");
    // The script waits in show(); the session is back here meanwhile.
    assert!(o.waiting, "{o:?}");
    assert_eq!(o.output, ["before"]);
    assert_eq!(s.script_ui.windows.len(), 1);
    let w = s.script_ui.windows[0].clone();
    assert!(w.modal && w.kind == WindowKind::Dialog);
    // The app keeps working while the dialog is up.
    s.execute("comp.new", json!({"name": "Other", "width": 64, "height": 64, "duration": 1})).unwrap();
    s.execute("scriptui.set", json!({"widget": "#1", "value": "Shot 010"})).unwrap();
    s.execute("scriptui.click", json!({"widget": "30 fps"})).unwrap();
    let w = s.script_ui.windows[0].clone();
    assert!(!w.root.children[1].checked && w.root.children[2].checked, "radio buttons are exclusive");
    // OK closes the dialog with 1: the script runs on.
    let r = s.execute("scriptui.click", json!({"widget": "ok"})).unwrap();
    assert_eq!(r["output"], "result 1 Shot 010 30", "{r}");
    assert_eq!(r["result"], 1);
    assert!(r.get("waiting").is_none());
    assert!(s.script_ui.windows.is_empty());
    let names = comp_names(&s);
    assert!(names.contains(&"Shot 010".to_string()) && names.contains(&"Other".to_string()), "{names:?}");
    // Cancel (or closing the window) returns 2.
    let o = run_code(&mut s, DIALOG, "dialog.jsx");
    assert!(o.waiting);
    let r = s.execute("scriptui.close", json!({})).unwrap();
    assert_eq!(r["output"], "result 2 Untitled 24");
    assert_eq!(comp_names(&s).len(), 2);
}

#[test]
fn layout_and_handler_errors() {
    let mut s = session();
    let code = r#"
    var w = new Window("palette", "L");
    var g = w.add("group");
    g.orientation = "row";
    var a = g.add("button", undefined, "A");
    var b = g.add("button", undefined, "B");
    b.preferredSize = [120, 30];
    var p = w.add("panel", undefined, "Options");
    p.add("checkbox", undefined, "One");
    var bad = w.add("button", undefined, "Bad");
    bad.onClick = function () { nope(); };
    w.layout.layout(true);
    w.show();
    [a.bounds.width, b.size.width, b.size.height, b.bounds[0] - a.bounds[0], w.bounds.width > 200, p.bounds.top > a.bounds.bottom]
    "#;
    let o = run_code(&mut s, code, "layout.jsx");
    assert!(o.error.is_none(), "{:?}", o.error);
    assert_eq!(o.result, json!([80, 120, 30, 90, true, true]));
    // An error in a handler is reported, the window stays.
    let r = s.execute("scriptui.click", json!({"widget": "Bad"})).unwrap();
    assert_eq!(r["ok"], false);
    assert!(r["error"]["message"].as_str().unwrap().contains("nope"), "{r}");
    assert_eq!(s.script_ui.windows.len(), 1);
    // Resource strings build windows too (see tests_ui_more).
    let o = run_code(&mut s, "new Window(\"dialog { text: 'x' }\").text", "res.jsx");
    assert_eq!(o.result, json!("x"));
    s.execute("scriptui.close", json!({})).unwrap();
}

#[test]
fn console_windows_run_inline() {
    let mut s = session();
    let req = effectcraft_engine::ScriptRequest {
        code: "var cw = new Window('palette', 'Console UI'); var cb = cw.add('button', undefined, 'Hi'); var hits = 0; cb.onClick = function () { hits++; writeLn('hit ' + hits); }; cw.show(); 1",
        name: "Script Console",
        console: true,
    };
    let o = crate::run(&mut s, &req);
    assert!(o.error.is_none(), "{:?}", o.error);
    assert_eq!(s.script_ui.windows.len(), 1);
    let r = s.execute("scriptui.click", json!({"widget": "Hi"})).unwrap();
    assert_eq!(r["output"], "hit 1");
    // The console context sees the handler's state.
    let o = crate::run(&mut s, &effectcraft_engine::ScriptRequest { code: "hits", name: "Script Console", console: true });
    assert_eq!(o.result, json!(1));
    // Dialogs don't block in the console.
    let o = crate::run(
        &mut s,
        &effectcraft_engine::ScriptRequest { code: "var dd = new Window('dialog', 'D'); dd.show(); 'went on'", name: "Script Console", console: true },
    );
    assert_eq!(o.result, json!("went on"));
    assert_eq!(s.script_ui.windows.len(), 2);
    s.execute("scriptui.close", json!({"window": "D"})).unwrap();
    s.execute("scriptui.close", json!({"window": "Console UI"})).unwrap();
    assert!(s.script_ui.windows.is_empty());
}

fn solid(s: &mut Session, name: &str, at: f64) -> u64 {
    let id = s.execute("layer.newSolid", json!({"name": name, "color": "#808080", "width": 20, "height": 20})).unwrap()["layer"].as_u64().unwrap();
    s.execute("layer.timing", json!({"layers": [id], "in": at})).unwrap();
    id
}

#[test]
fn sample_scripts_and_installing() {
    let mut s = session();
    s.execute("comp.new", json!({"name": "Main", "width": 400, "height": 200, "duration": 10})).unwrap();
    for (n, at) in [("C", 2.0), ("A", 0.0), ("B", 1.0)] {
        solid(&mut s, n, at);
    }
    // File ▸ Scripts lists the samples.
    let list = s.execute("file.scripts.list", json!({})).unwrap();
    let names: Vec<&str> = list.as_array().unwrap().iter().map(|e| e["name"].as_str().unwrap()).collect();
    for want in ["Rename Layers.jsx", "Sort Layers by In Point.jsx", "Create Null at Selected Layers.jsx", "Render Queue Batch.jsx", "Layer Tools.jsx"] {
        assert!(names.contains(&want), "{names:?}");
    }
    // Sort Layers by In Point (all layers when none are selected).
    s.execute("edit.deselectAll", json!({})).unwrap();
    s.execute("file.runScript", json!({"name": "Sort Layers by In Point.jsx"})).unwrap();
    assert_eq!(layer_names(&s), ["A", "B", "C"]);
    assert!(s.undo());
    assert_eq!(layer_names(&s), ["B", "A", "C"]);
    // Create Null at Selected Layers.
    let ids: Vec<u64> = s.active_comp().unwrap().layers.iter().take(2).map(|l| l.id.0).collect();
    s.execute("layer.select", json!({"layers": ids})).unwrap();
    s.execute("file.runScript", json!({"name": "Create Null at Selected Layers.jsx"})).unwrap();
    let c = s.active_comp().unwrap();
    let null = c.layers.iter().find(|l| l.name == "Centroid").unwrap();
    assert!(c.layers.iter().filter(|l| ids.contains(&l.id.0)).all(|l| l.parent == Some(null.id)));
    // Rename Layers: a dialog; fill it in and press OK.
    s.execute("layer.select", json!({"layers": ids})).unwrap();
    let r = s.execute("file.runScript", json!({"name": "Rename Layers.jsx"})).unwrap();
    assert_eq!(r["waiting"], true);
    s.execute("scriptui.set", json!({"widget": "#11", "value": "Shot_"})).unwrap();
    s.execute("scriptui.click", json!({"widget": "Number the layers"})).unwrap();
    s.execute("scriptui.click", json!({"widget": "ok"})).unwrap();
    let names = layer_names(&s);
    assert!(names.contains(&"Shot_B 1".to_string()) && names.contains(&"Shot_A 2".to_string()), "{names:?}");
    // Install a script and a ScriptUI panel (they live in the settings store).
    let dir = std::env::temp_dir().join(format!("ec-scripts-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("Hello.jsx");
    std::fs::write(&file, "writeLn('hello from ' + $.fileName); 42").unwrap();
    s.execute("file.installScript", json!({"path": file.to_string_lossy()})).unwrap();
    let panel = dir.join("Mini Panel.jsx");
    std::fs::write(&panel, "var p = this; p.add('button', undefined, 'Go').onClick = function () { writeLn('go'); }; p.layout.layout(true);").unwrap();
    s.execute("file.installScriptUIPanel", json!({"path": panel.to_string_lossy()})).unwrap();
    let list = s.execute("file.scripts.list", json!({})).unwrap();
    assert!(list.as_array().unwrap().iter().any(|e| e["name"] == "Hello.jsx" && e["source"] == "installed" && e["panel"] == false));
    assert!(list.as_array().unwrap().iter().any(|e| e["name"] == "Mini Panel.jsx" && e["panel"] == true));
    let r = s.execute("file.runScript", json!({"name": "Hello.jsx"})).unwrap();
    assert_eq!(r["result"], 42);
    // Window ▸ Mini Panel.jsx: a dockable panel; `this` is the panel.
    let r = s.execute("window.scriptPanel", json!({"name": "Mini Panel.jsx"})).unwrap();
    let wid = r["window"].as_u64().unwrap();
    let w = s.script_ui.window(wid as u32).unwrap().clone();
    assert_eq!((w.kind, w.title.as_str()), (WindowKind::Panel, "Mini Panel"));
    let r = s.execute("scriptui.click", json!({"window": wid, "widget": "Go"})).unwrap();
    assert_eq!(r["output"], "go");
    // Opening it again brings the same panel forward.
    let r = s.execute("window.scriptPanel", json!({"name": "Mini Panel.jsx"})).unwrap();
    assert_eq!(r["window"], wid);
    // The sample panel docks too, and works.
    let r = s.execute("window.scriptPanel", json!({"name": "Layer Tools.jsx"})).unwrap();
    let tools = r["window"].as_u64().unwrap();
    let before = s.active_comp().unwrap().layers.len();
    s.execute("layer.select", json!({"layers": ids})).unwrap();
    s.execute("scriptui.click", json!({"window": tools, "widget": "Null at Centroid"})).unwrap();
    assert_eq!(s.active_comp().unwrap().layers.len(), before + 1);
    s.execute("scriptui.close", json!({"window": tools})).unwrap();
    s.execute("scriptui.close", json!({"window": wid})).unwrap();
    assert!(s.execute("file.installScript", json!({"path": "/nope/x.txt"})).is_err());
    s.execute("file.uninstallScript", json!({"name": "Hello.jsx"})).unwrap();
    assert!(s.execute("file.runScript", json!({"name": "Hello.jsx"})).is_err());
    let _ = std::fs::remove_dir_all(&dir);
    let _: Value = json!(null);
}

const PICK_AUDIO: &str = r#"
var d = new Window("dialog", "Pick Audio");
var song = d.add("edittext", undefined, "", { name: "song" });
var browse = d.add("button", undefined, "Browse...", { name: "browse" });
browse.onClick = function () {
  var f = File.openDialog("Select a song", "Audio:*.MP3;*.wav,All files:*.*");
  song.text = f ? f.fsName : "(cancelled)";
};
var where = d.add("button", undefined, "Folder...", { name: "where" });
where.onClick = function () {
  var f = Folder.selectDialog("Output folder");
  song.text = f instanceof Folder ? "folder " + f.fsName : "(cancelled)";
};
d.add("button", undefined, "OK", { name: "ok" });
var r = d.show();
r + " " + song.text
"#;

/// #2778: File.openDialog, Folder.selectDialog… in a dialog's Browse… handler. With a frontend
/// that shows scripts' file dialogs, the script waits for `scriptui.fileDialog`'s answer (the
/// picked files, or null when cancelled); headless runs get null at once.
#[test]
fn file_dialogs_wait_for_their_answer() {
    let mut s = session();
    // Headless: nothing shows a dialog, so the script never waits on one.
    let o = run_code(&mut s, r#"var f = File.openDialog("Pick"); f === null ? "none" : "picked""#, "headless.jsx");
    assert!(!o.waiting && o.error.is_none(), "{o:?}");
    assert_eq!(o.result, json!("none"));
    assert!(s.script_ui.file_dialogs.is_empty());

    s.script_ui.answers_file_dialogs = true;
    // At the top of a script, with multiSelect: an array of Files.
    let o = run_code(&mut s, r#"var fs = File.openDialog("Pick scripts", "*.jsx", true); fs ? fs.length + " " + fs[1].name : "none""#, "top.jsx");
    assert!(o.waiting, "{o:?}");
    let asked = s.execute("scriptui.fileDialogs", json!({})).unwrap();
    assert_eq!(asked[0]["kind"], "open", "{asked}");
    assert_eq!((asked[0]["prompt"].clone(), asked[0]["exts"].clone(), asked[0]["many"].clone()), (json!("Pick scripts"), json!(["jsx"]), json!(true)));
    let r = s.execute("scriptui.fileDialog", json!({"paths": ["/a/x.jsx", "/b/y.jsx"]})).unwrap();
    assert_eq!(r["result"], "2 y.jsx", "{r}");
    assert!(s.script_ui.file_dialogs.is_empty());

    // In a modal dialog's Browse… handler.
    let o = run_code(&mut s, PICK_AUDIO, "pick.jsx");
    assert!(o.waiting, "{o:?}");
    let r = s.execute("scriptui.click", json!({"widget": "browse"})).unwrap();
    assert_eq!(r["waiting"], true, "{r}");
    let asked = s.script_ui.file_dialogs.clone();
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].exts, ["mp3", "wav"], "the filter's extensions, `*.*` adds none");
    assert_eq!((asked[0].label.as_str(), asked[0].any, asked[0].many), ("Audio", true, false));
    // An answer for another dialog (a stale one) is refused; this one still waits.
    let e = s.execute("scriptui.fileDialog", json!({"id": asked[0].id + 1000, "paths": null})).unwrap_err().to_string();
    assert!(e.contains("no such file dialog"), "{e}");
    assert_eq!(s.script_ui.file_dialogs.len(), 1);
    // The dialog's controls wait for the answer.
    let e = s.execute("scriptui.click", json!({"widget": "ok"})).unwrap_err().to_string();
    assert!(e.contains("waiting for its file dialog"), "{e}");
    // Cancelled: null.
    s.execute("scriptui.fileDialog", json!({"paths": null})).unwrap();
    let song = |s: &Session| s.script_ui.windows[0].root.lookup(&json!("song")).map(|w| w.text.clone()).unwrap_or_default();
    assert_eq!(song(&s), "(cancelled)");
    s.execute("scriptui.click", json!({"widget": "browse"})).unwrap();
    // Only one file without multiSelect.
    s.execute("scriptui.fileDialog", json!({"paths": ["/media/song.wav", "/media/other.wav"]})).unwrap();
    assert_eq!(song(&s), "/media/song.wav");
    s.execute("scriptui.click", json!({"widget": "where"})).unwrap();
    assert_eq!(s.script_ui.file_dialogs[0].kind, effectcraft_engine::scriptui::FileDialogKind::Folder);
    s.execute("scriptui.fileDialog", json!({"paths": ["/media/out"]})).unwrap();
    assert_eq!(song(&s), "folder /media/out");
    let r = s.execute("scriptui.click", json!({"widget": "ok"})).unwrap();
    assert_eq!(r["result"], "1 folder /media/out", "{r}");
    // Nothing waits any more.
    assert!(s.execute("scriptui.fileDialog", json!({"paths": null})).is_err());

    // A file dialog whose answer never comes doesn't trap its script window: closing it cancels
    // the file dialog, then closes the window.
    let o = run_code(&mut s, PICK_AUDIO, "pick.jsx");
    assert!(o.waiting, "{o:?}");
    s.execute("scriptui.click", json!({"widget": "browse"})).unwrap();
    assert_eq!(s.script_ui.file_dialogs.len(), 1);
    let r = s.execute("scriptui.close", json!({})).unwrap();
    assert_eq!(r["result"], "2 (cancelled)", "{r}");
    assert!(s.script_ui.windows.is_empty() && s.script_ui.file_dialogs.is_empty());
}

/// #3241: what the user picks in a script's file dialog is readable by that script without
/// Allow Scripts to Write Files (read, exists, a picked folder's contents); nothing else outside
/// the project is, no other script can read it, and a picked save path is still not writable.
#[test]
fn files_picked_in_a_file_dialog_can_be_read_by_their_script() {
    let dir = std::env::temp_dir().join(format!("ec-script-picked-{}", std::process::id()));
    let (proj, media) = (dir.join("proj"), dir.join("media"));
    std::fs::create_dir_all(&proj).unwrap();
    std::fs::create_dir_all(&media).unwrap();
    for name in ["song.txt", "other.txt"] {
        std::fs::write(dir.join(name), name).unwrap();
    }
    std::fs::write(media.join("in.txt"), "in media").unwrap();
    let q = |p: std::path::PathBuf| serde_json::to_string(&p.to_string_lossy()).unwrap();
    let mut s = session();
    s.path = Some(proj.join("p.ecproj").to_string_lossy().to_string());
    s.script_ui.answers_file_dialogs = true;
    // Reads a File: its text, or "refused" when opening it throws.
    const PEEK: &str = r#"function peek(f) { try { f.open("r"); var t = f.read(); f.close(); return t; } catch (e) { return "refused"; } }"#;
    let code = format!(
        r#"{PEEK}
        var song = File.openDialog("Pick"); var folder = Folder.selectDialog("Pick a folder"); var target = File.saveDialog("Save as");
        var wrote; try {{ target.open("w"); target.write("x"); target.close(); wrote = true; }} catch (e) {{ wrote = false; }}
        JSON.stringify([song.exists, peek(song), peek(new File({other})), folder.getFiles().length, peek(new File({inside})), wrote])"#,
        other = q(dir.join("other.txt")),
        inside = q(media.join("in.txt")),
    );
    let answer = |s: &mut Session, path: std::path::PathBuf| s.execute("scriptui.fileDialog", json!({"paths": [path.to_string_lossy()]})).unwrap();
    let o = run_code(&mut s, &code, "pick.jsx");
    assert!(o.waiting, "{o:?}");
    answer(&mut s, dir.join("song.txt"));

    // The pick belongs to the script that asked: another script, run while it still waits, can't read it
    let other = format!("{PEEK} peek(new File({}))", q(dir.join("song.txt")));
    let o = run_code(&mut s, &other, "other.jsx");
    assert_eq!(o.result, json!("refused"), "{o:?}");

    answer(&mut s, media.clone());
    let r = answer(&mut s, dir.join("saved.txt"));
    assert_eq!(r["result"], json!(r#"[true,"song.txt","refused",1,"in media",false]"#), "{r}");
    assert!(!dir.join("saved.txt").exists());
    // Nor after the script ended
    let later = format!("{PEEK} peek(new File({})) + peek(new File({}))", q(dir.join("song.txt")), q(media.join("in.txt")));
    let o = run_code(&mut s, &later, "later.jsx");
    assert_eq!(o.result, json!("refusedrefused"), "{o:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// #3241: a file picked in an open dialog grants that path only. When a folder stands at the
/// picked path (here a folder is picked in the open dialog), what is inside it stays refused;
/// only a folder dialog's pick grants its contents.
#[test]
fn a_picked_file_does_not_grant_what_is_inside_a_folder_at_its_path() {
    let dir = std::env::temp_dir().join(format!("ec-script-picked-file-{}", std::process::id()));
    let item = dir.join("item.txt");
    std::fs::create_dir_all(&item).unwrap();
    std::fs::write(item.join("private.txt"), "private").unwrap();
    std::fs::create_dir_all(dir.join("proj")).unwrap();
    let mut s = session();
    s.path = Some(dir.join("proj").join("p.ecproj").to_string_lossy().to_string());
    s.script_ui.answers_file_dialogs = true;
    let inside = serde_json::to_string(&item.join("private.txt").to_string_lossy()).unwrap();
    let at_pick = serde_json::to_string(&item.to_string_lossy()).unwrap();
    let code = format!(
        r#"function peek(f) {{ try {{ f.open("r"); var t = f.read(); f.close(); return t; }} catch (e) {{ return "refused"; }} }}
        function list(p) {{ try {{ return String(new Folder(p).getFiles().length); }} catch (e) {{ return "refused"; }} }}
        File.openDialog("Pick"); peek(new File({inside})) + " " + list({at_pick})"#
    );
    let o = run_code(&mut s, &code, "pick.jsx");
    assert!(o.waiting, "{o:?}");
    let r = s.execute("scriptui.fileDialog", json!({"paths": [item.to_string_lossy()]})).unwrap();
    // Neither reading inside the folder at the picked path nor listing it.
    assert_eq!(r["result"], json!("refused refused"), "{r}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// #3241: a path the same script picks again is recorded once, so a long-lived script that keeps
/// picking the same file doesn't grow the list (and the scan of it on every file operation).
#[test]
fn picking_the_same_path_again_is_recorded_once() {
    let mut s = session();
    s.script_ui.answers_file_dialogs = true;
    let o = run_code(&mut s, r#"File.openDialog("a"); File.openDialog("b"); File.openDialog("c"); "done""#, "pick.jsx");
    assert!(o.waiting, "{o:?}");
    s.execute("scriptui.fileDialog", json!({"paths": ["/media/song.wav"]})).unwrap();
    assert_eq!(s.script_ui.picked_paths.len(), 1);
    // Same path again, still waiting on the third dialog.
    s.execute("scriptui.fileDialog", json!({"paths": ["/media/song.wav"]})).unwrap();
    assert_eq!(s.script_ui.picked_paths.len(), 1, "{:?}", s.script_ui.picked_paths);
    s.execute("scriptui.fileDialog", json!({"paths": ["/media/other.wav"]})).unwrap();
}

/// A script can't answer or close another script's waiting file dialog (it would take the dialog
/// off the list and leave its script waiting for good): refused, and the window still closes.
#[test]
fn scripts_cannot_strand_a_waiting_file_dialog() {
    let mut s = session();
    s.script_ui.answers_file_dialogs = true;
    let o = run_code(&mut s, PICK_AUDIO, "pick.jsx");
    assert!(o.waiting, "{o:?}");
    s.execute("scriptui.click", json!({"widget": "browse"})).unwrap();
    let (window, id) = (s.script_ui.windows[0].id, s.script_ui.file_dialogs[0].id);
    // From the Script Console.
    for (command, params) in [("scriptui.close", json!({"window": window})), ("scriptui.fileDialog", json!({"id": id, "paths": ["/x.wav"]}))] {
        let code = format!("try {{ __exec({command:?}, {:?}); \"ran\" }} catch (e) {{ \"refused\" }}", params.to_string());
        let o = crate::run(&mut s, &effectcraft_engine::ScriptRequest { code: &code, name: "console", console: true });
        assert_eq!(o.result, json!("refused"), "{command}: {o:?}");
        assert_eq!(s.script_ui.file_dialogs.len(), 1, "{command}: the dialog still waits");
    }
    let r = s.execute("scriptui.close", json!({"window": window})).unwrap();
    assert_eq!(r["result"], "2 (cancelled)", "{r}");
    assert!(s.script_ui.windows.is_empty() && s.script_ui.file_dialogs.is_empty());
}

#[test]
fn file_dialog_filters_name_their_extensions() {
    use crate::ui::filter_exts;
    assert_eq!(filter_exts("*.jsx"), ["jsx"]);
    assert_eq!(filter_exts("Audio:*.MP3;*.wav,All files:*.*"), ["mp3", "wav"]);
    assert_eq!(filter_exts("Images (*.png, *.jpg)|*.png;*.jpg"), ["png", "jpg"]);
    assert!(filter_exts("*.*").is_empty() && filter_exts("").is_empty() && filter_exts("*.").is_empty());
    use crate::ui::{filter_any, filter_label};
    assert_eq!(filter_label("Audio:*.mp3;*.wav,All files:*.*"), "Audio");
    assert_eq!(filter_label("Images (*.png, *.jpg)|*.png;*.jpg"), "Images");
    assert_eq!(filter_label("*.jsx"), "");
    assert!(filter_any("Audio:*.mp3,All files:*.*") && filter_any("Any|*"));
    assert!(!filter_any("*.jsx") && !filter_any(""));
}

#[test]
fn text_properties_come_in_after_effects_order() {
    let mut s = session();
    s.execute("comp.new", json!({"name": "Main", "width": 320, "height": 180, "duration": 2})).unwrap();
    let o = run_code(
        &mut s,
        r#"
var t = app.project.activeItem.layers.addText("hi").property("ADBE Text Properties");
var names = [];
for (var i = 1; i <= t.numProperties; i++) names.push(t.property(i).matchName);
var an = t.property(4).addProperty("ADBE Text Animator");
an.property(1).addProperty("ADBE Text Selector");
var adv = an.property(1).property(1).property(7);
adv.property("ADBE Text Selector Smoothness").setValue(0);
names.push(adv.matchName);
names.join(",")
"#,
        "t.jsx",
    );
    assert_eq!(
        o.result,
        json!("ADBE Text Document,ADBE Text Path Options,ADBE Text More Options,ADBE Text Animators,ADBE Text Range Advanced"),
        "{:?}",
        o.error
    );
}

#[test]
fn source_kinds_marker_keys_class_names_and_essential_properties() {
    let mut s = session();
    s.execute("comp.new", json!({"name": "C", "width": 100, "height": 100, "duration": 1, "frameRate": 24})).unwrap();
    let o = run_code(
        &mut s,
        "var sol = app.project.activeItem.layers.addSolid([1, 0, 0], 'S', 10, 10, 1), fx = sol.property('ADBE Effect Parade').addProperty('ADBE Dropdown Control'); fx.property(1).setPropertyParameters(['A', 'B']); \
         var popup = sol.property('ADBE Effect Parade').addProperty('ADBE Gaussian Blur 2').property(2), refused = false; try { popup.setPropertyParameters(['A']); } catch (e) { refused = true; } \
         [sol.source.mainSource instanceof SolidSource, sol.source.mainSource instanceof FileSource, (fx.property(1).setValue(2), fx.property(1).value), refused].join('|')",
        "t.jsx",
    );
    assert_eq!(o.result, json!("true|false|2|true"), "{:?}", o.error);
    // Marker keys read like hold keys.
    let o = run_code(
        &mut s,
        "var m = app.project.activeItem.markerProperty; m.setValueAtTime(1, new MarkerValue('m')); [m.keyInInterpolationType(1) === KeyframeInterpolationType.HOLD, m.keyOutTemporalEase(1).length].join('|')",
        "t.jsx",
    );
    assert_eq!(o.result, json!("true|1"), "{:?}", o.error);
    // Class names through Object.prototype.toString (callable layers and properties too).
    let o = run_code(
        &mut s,
        "var c = app.project.activeItem, L = c.layers.addNull(), t = function (v) { return Object.prototype.toString.call(v).slice(8, -1); }; \
         [t(app), t(app.project), t(c), t(L), t(L.transform), t(L.transform.position), t(new File('a')), t(new Folder('a')), t(L.marker)].join('|')",
        "t.jsx",
    );
    assert_eq!(o.result, json!("Application|Project|CompItem|AVLayer|PropertyGroup|Property|File|Folder|Property"), "{:?}", o.error);
    // A precomp layer's Essential Properties: `essentialProperty` and "ADBE Layer Overrides" list the
    // template's properties, which take values; a solid has the slot, empty.
    let o = run_code(
        &mut s,
        "var inner = app.project.items.addComp('Inner', 100, 100, 1, 2, 25), sl = inner.layers.addSolid([1, 0, 0], 'S', 100, 100, 1); \
         sl.transform.opacity.addToMotionGraphicsTemplateAs(inner, 'Op'); \
         var outer = app.project.items.addComp('Outer', 100, 100, 1, 2, 25), L = outer.layers.add(inner), so = outer.layers.addSolid([0, 0, 1], 'B', 10, 10, 1); \
         var g = L.essentialProperty, p = g.property(1); p.setValue(40); \
         outer.openInViewer(); p.selected = true; L.transform.opacity.selected = true; so.transform.rotation.expression = \"thisComp.layer('Inner')(13).matchName.length\"; \
         [g.matchName, g.numProperties, L.property('ADBE Layer Overrides').numProperties, p.name, p.value, so.essentialProperty.numProperties, \
          p.essentialPropertySource.matchName, p.essentialPropertySource.propertyGroup(2).name, so.transform.opacity.essentialPropertySource, \
          outer.selectedProperties.map(function (p) { return p.name; }), so.transform.rotation.value].join('|')",
        "t.jsx",
    );
    // (20: the length of "ADBE Layer Overrides" in the formula)
    assert_eq!(o.result, json!("ADBE Layer Overrides|1|1|Op|40|0|ADBE Opacity|S||Opacity,Op|20"), "{:?}", o.error);
}
