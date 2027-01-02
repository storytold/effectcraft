//! End-to-end tests of the agent CLI: JSON output, project round-trips, rendering and MCP over stdio.

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};

use serde_json::{Value, json};

/// The CLI with the suite's `AI-MCP` flag off, so plain `mcp` runs headless whatever this
/// machine's ArtCraft Launcher allows; a test that wants it on sets the flag itself.
fn bin() -> Command {
    let mut command = Command::new(crate::binary());
    command.env("CRAFT_FLAGS", "-AI-MCP");
    command
}

/// Run with `--json`; returns (exit code, parsed stdout).
fn run_json(args: &[&str]) -> (i32, Value) {
    let out = bin().args(args).arg("--json").output().unwrap();
    let stdout = String::from_utf8(out.stdout).unwrap();
    let v =
        serde_json::from_str(stdout.trim()).unwrap_or_else(|e| panic!("{args:?}: not JSON ({e}): {stdout}\nstderr: {}", String::from_utf8_lossy(&out.stderr)));
    (out.status.code().unwrap_or(-1), v)
}

fn ok_json(args: &[&str]) -> Value {
    let (code, v) = run_json(args);
    assert_eq!(code, 0, "{args:?}: {v}");
    v
}

/// `std::fs::canonicalize` without Windows' `\\?\` verbatim prefix, which a child's `current_dir()` never reports.
fn canonical(path: &std::path::Path) -> std::io::Result<PathBuf> {
    let path = std::fs::canonicalize(path)?;
    let plain = path.to_str().and_then(|s| s.strip_prefix(r"\\?\")).filter(|s| s.as_bytes().get(1) == Some(&b':'));
    Ok(plain.map(PathBuf::from).unwrap_or(path))
}

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("ec-cli-test-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    // macOS's `/var` is a symlink to `/private/var`: a child process resolves its working
    // directory through `current_dir()`, which is canonical, so compare canonical paths.
    canonical(&d).unwrap_or(d).join(name)
}

/// #3941: a command-line session reads the system's memory at start, so its caches share the
/// budget of the installed RAM (as in the desktop app), not the budget for unknown RAM.
#[test]
fn the_caches_follow_the_installed_ram() {
    let Some(memory) = effectcraft_engine::sysinfo::memory() else {
        eprintln!("the system's memory can't be read here: not checked");
        return;
    };
    let v = ok_json(&["exec", "help.systemReport", r#"{"quiet":true}"#, "--empty"]);
    let reduced = v["caches"]["reduced"].as_bool().unwrap();
    let want = effectcraft_engine::prefs::Prefs::default().memory_budget(Some(memory), reduced).bytes;
    let gb = |b: usize| format!("{:.1} GB", b as f64 / (1u64 << 30) as f64);
    assert_eq!(v["caches"]["budget"], gb(want), "{v}");
}

#[test]
fn info_and_commands() {
    let v = ok_json(&["info"]);
    assert_eq!(v["mode"], "headless");
    assert!(v["commands"].as_u64().unwrap() > 50);
    assert!(v["activeComp"]["layers"].as_array().unwrap().len() > 1, "demo project by default");

    let v = ok_json(&["commands", "--filter", "layer.new"]);
    let ids: Vec<&str> = v.as_array().unwrap().iter().map(|c| c["id"].as_str().unwrap()).collect();
    assert!(ids.contains(&"layer.newSolid") && ids.contains(&"layer.newText"));
    assert!(ids.iter().all(|i| i.contains("layer.new") || !i.is_empty()));
}

/// The agent-interface audit (CLI side): `exec --list` lists every registered engine command
/// with its label, params doc and (with `--schemas`) params JSON Schema, and `exec` routes every
/// id to its command (an unknown parameter is rejected by that command).
#[test]
fn exec_list_covers_every_engine_command() {
    let v = ok_json(&["exec", "--list", "--schemas", "--empty"]);
    let listed: std::collections::HashMap<&str, &Value> = v.as_array().unwrap().iter().map(|c| (c["id"].as_str().unwrap(), c)).collect();
    let specs = effectcraft_engine::command_specs();
    assert_eq!(listed.len(), specs.len());
    for spec in specs {
        let c = listed.get(spec.id).unwrap_or_else(|| panic!("`exec --list` misses {}", spec.id));
        assert_eq!(c["label"], spec.label);
        // Empty docs (`{}`) are dropped from the compact listing.
        assert!(c["params"] == spec.params || (spec.params == "{}" && c["params"].is_null()), "{}: {}", spec.id, c["params"]);
        assert_eq!(c["schema"]["type"], "object", "{}", spec.id);
    }
    // Routing: a few ids through a real process (all ids are checked in-process by the MCP audit).
    for id in ["comp.new", "layer.newText", "effect.apply", "file.saveAs", "render.frame"].into_iter().filter(|i| listed.contains_key(i)) {
        let (code, v) = run_json(&["exec", id, r#"{"__audit":1}"#, "--empty"]);
        assert_eq!(code, 1, "{id}: {v}");
        assert!(v["error"].as_str().unwrap().contains("unknown parameter"), "{id}: {v}");
    }
}

#[test]
fn exec_set_get_with_saved_project() {
    let proj = tmp("edit.ecproj");
    let p = proj.to_str().unwrap();
    let v = ok_json(&["exec", "comp.new", "--params", r#"{"name":"Main","width":320,"height":180,"duration":3}"#, "--empty", "--save-as", p]);
    assert_eq!(v["saved"], p);
    // Positional params + positional project + in-place save.
    let v = ok_json(&["exec", "layer.newSolid", r##"{"color":"#00ff00","name":"Green"}"##, p, "--save"]);
    assert!(v["result"]["layer"].is_u64());

    let v = ok_json(&["set", "Main", "Green", "transform/opacity", "25", "--project", p, "--save"]);
    assert_eq!(v["result"]["value"], 25.0);
    ok_json(&["set", "Main", "#1", "transform/position", "[0,90]", "--time", "0", p, "--save"]);
    ok_json(&["set", "Main", "#1", "transform/position", "[320,90]", "--time", "2", p, "--save"]);

    let v = ok_json(&["get", "Main", "#1", "transform/position", "--time", "1", p]);
    assert_eq!(v["keys"].as_array().unwrap().len(), 2);
    assert!((v["value"][0].as_f64().unwrap() - 160.0).abs() < 1.0, "{v}");
    assert_eq!(ok_json(&["get", "-", "Green", "transform/opacity", p])["value"], 25.0);

    let v = ok_json(&["props", "Main", "#1", p]);
    assert_eq!(v["name"], "Green");
    let tree = v["properties"]["children"].as_array().unwrap();
    assert!(!tree.is_empty());
    // The human (flat) listing shows paths.
    let out = bin().args(["props", "Main", "#1", p]).output().unwrap();
    assert!(String::from_utf8_lossy(&out.stdout).contains("transform/position"));

    // Several commands in one process.
    let v = ok_json(&["run", p, "time.set", r#"{"time":1}"#, "project.summary"]);
    assert_eq!(v[1]["result"]["time"], v[0]["result"]["time"], "{v}");
}

/// #2928: the text listing gives an enum's label next to its number (0-based, unlike After
/// Effects scripting), the way `props --json` lists its `options`.
#[test]
fn props_lists_enum_labels() {
    let proj = tmp("enum-labels.ecproj");
    let p = proj.to_str().unwrap();
    let anim = r#"{"layer":"t","properties":["opacity"]}"#;
    ok_json(&[
        "run",
        "comp.new",
        r#"{"name":"T","width":64,"height":36}"#,
        "layer.newText",
        r#"{"text":"AB","name":"t"}"#,
        "layer.addTextAnimator",
        anim,
        "--empty",
        "--save-as",
        p,
    ]);
    ok_json(&["set", "T", "t", "text/animators/animator/selectors/rangeSelector/advanced/shape", "1", p, "--save"]);
    let out = bin().args(["props", "T", "t", p]).output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    let shape = text.lines().find(|l| l.contains("advanced/shape")).unwrap_or_else(|| panic!("no shape line in:\n{text}"));
    assert!(shape.trim_end().ends_with("enum     1 (Ramp Up)"), "{shape}");
    let units = text.lines().find(|l| l.contains("advanced/units")).unwrap_or_default();
    assert!(units.trim_end().ends_with("0 (Percentage)"), "{units}");
    let size = text.lines().find(|l| l.contains("transform/opacity")).unwrap_or_default();
    assert!(size.trim_end().ends_with("100.0"), "a number without options stays bare: {size}");
}

/// A project in a new folder of its own, for the save lock tests (#2851).
fn lock_test_project(tag: &str) -> (PathBuf, String) {
    let dir = tmp(&format!("lock-{tag}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let proj = dir.join("p.ecproj").to_str().unwrap().to_string();
    ok_json(&["exec", "project.newFolder", r#"{"name":"start"}"#, "--empty", "--save-as", &proj]);
    (dir, proj)
}

/// The lock of the project file `name`, held by this process.
fn hold_lock(dir: &std::path::Path, name: &str) -> std::fs::File {
    let lock = std::fs::File::options().create(true).truncate(false).read(true).write(true).open(dir.join(format!(".{name}.lock"))).unwrap();
    lock.lock().unwrap();
    lock
}

/// Start a run that has to wait for a lock this process holds; returns once it says it is waiting.
fn start_waiting_run(args: &[&str]) -> std::process::Child {
    let mut child = bin().args(args).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap();
    let mut stderr = BufReader::new(child.stderr.take().unwrap());
    let mut line = String::new();
    while !line.contains("waiting for another run saving") {
        line.clear();
        assert_ne!(stderr.read_line(&mut line).unwrap(), 0, "{args:?} ended without waiting");
    }
    assert!(child.try_wait().unwrap().is_none(), "{args:?} did not wait");
    child
}

/// Folder names in a saved project.
fn has_folder(proj: &str, name: &str) -> bool {
    std::fs::read_to_string(proj).unwrap().contains(&format!("\"{name}\""))
}

#[test]
fn parallel_saves_keep_every_edit() {
    let (dir, proj) = lock_test_project("parallel");
    let names = |writer: usize| (0..300).map(move |i| format!("edit-{writer}-{i}"));
    let mut writers: Vec<_> = (0..4)
        .map(|_| {
            bin()
                .args(["run", "--project", &proj, "--commands", "-", "--save"])
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap()
        })
        .collect();
    // Each writer reads its whole script before it opens the project, so closing the stdins together
    // starts all the edits at once, and long scripts keep each read-to-save span over the others.
    for (n, writer) in writers.iter_mut().enumerate() {
        let script: String = names(n).map(|name| format!("{}\n", json!({"command": "project.newFolder", "params": {"name": name}}))).collect();
        writer.stdin.take().unwrap().write_all(script.as_bytes()).unwrap();
    }
    for mut writer in writers {
        assert!(writer.wait().unwrap().success());
    }
    let lost: Vec<String> = (0..4).flat_map(names).filter(|name| !has_folder(&proj, name)).collect();
    assert!(lost.is_empty(), "lost {} edits: {lost:?}", lost.len());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_save_in_place_waits_for_the_lock_then_edits_the_latest_project() {
    let (dir, proj) = lock_test_project("wait");
    for save in [&["--save"][..], &["--save-as", proj.as_str()]] {
        let held = hold_lock(&dir, "p.ecproj");
        let before = std::fs::read(&proj).unwrap();
        let params = json!({"name": format!("waited-{}", save.len())}).to_string();
        let args = [&["exec", "project.newFolder", &params, "--project", &proj][..], save].concat();
        let mut child = start_waiting_run(&args);
        assert_eq!(std::fs::read(&proj).unwrap(), before, "{save:?} wrote while another run held the lock");
        // an edit made meanwhile by the holder must survive: the waiter reads only after the lock is free
        let held_params = json!({"name": format!("held-{}", save.len())}).to_string();
        ok_json(&["exec", "project.newFolder", &held_params, "--project", &proj, "--save-as", &format!("{proj}.tmp")]);
        std::fs::rename(format!("{proj}.tmp"), &proj).unwrap();
        drop(held);
        assert!(child.wait().unwrap().success(), "{save:?}");
        for want in [format!("waited-{}", save.len()), format!("held-{}", save.len())] {
            assert!(has_folder(&proj, &want), "{save:?} lost {want}");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Runs through a symlink take the same lock before and after a save, or a run still waiting on
/// the old one could overwrite a later run's save.
#[cfg(unix)]
#[test]
fn a_symlinked_project_keeps_its_lock_after_a_save() {
    let (dir, proj) = lock_test_project("symlink");
    let link = dir.join("link.ecproj");
    std::os::unix::fs::symlink(&proj, &link).unwrap();
    for name in [r#"{"name":"first"}"#, r#"{"name":"second"}"#] {
        let held = hold_lock(&dir, "link.ecproj");
        let mut child = start_waiting_run(&["exec", "project.newFolder", name, "--project", link.to_str().unwrap(), "--save"]);
        drop(held);
        assert!(child.wait().unwrap().success(), "{name}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn runs_that_do_not_save_in_place_ignore_the_lock() {
    let (dir, proj) = lock_test_project("ignore");
    let other = dir.join("other.ecproj").to_str().unwrap().to_string();
    let _held = hold_lock(&dir, "p.ecproj");
    let params = r#"{"name":"copy-only"}"#;
    let cases: [&[&str]; 3] = [
        &["info", "--project", &proj],
        &["exec", "project.newFolder", params, "--project", &proj],
        &["exec", "project.newFolder", params, "--project", &proj, "--save-as", &other],
    ];
    for args in cases {
        let mut child = bin().args(args).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if std::time::Instant::now() > deadline {
                let _ = child.kill();
                panic!("{args:?} is waiting for a lock it doesn't need");
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        assert!(status.success(), "{args:?}");
    }
    assert!(!has_folder(&proj, "copy-only"));
    assert!(has_folder(&other, "copy-only"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_missing_project_gets_no_lock_file_and_keeps_its_error() {
    let (dir, _) = lock_test_project("missing");
    let gone = dir.join("gone.ecproj").to_str().unwrap().to_string();
    let other = dir.join("other.ecproj").to_str().unwrap().to_string();
    // what opening it says, after the `effectcraft-cli <subcommand>: ` prefix
    let error = |args: &[&str]| {
        let out = bin().args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        stderr.split_once(": ").map(|(_, e)| e.to_string()).unwrap_or(stderr)
    };
    let plain = error(&["info", "--project", &gone]);
    assert!(plain.contains("gone.ecproj"), "{plain}");
    // saving in place, saving elsewhere, or not saving: the error is the one opening gives
    for save in [&["--save"][..], &["--save-as", gone.as_str()], &["--save-as", other.as_str()], &[]] {
        let args = [&["exec", "project.newFolder", r#"{"name":"copy-only"}"#, "--project", &gone][..], save].concat();
        assert_eq!(error(&args), plain, "{save:?}");
    }
    assert!(!dir.join(".gone.ecproj.lock").exists());
    assert!(!dir.join("other.ecproj").exists());
    // a project with --bridge stays a usage error
    assert_eq!(bin().args(["exec", "project.newFolder", "--bridge", "9877", "--project", &gone, "--save"]).output().unwrap().status.code(), Some(2));
    let _ = std::fs::remove_dir_all(&dir);
}

/// `run --args-file` reads its command / params pairs from a file, one per line: a batch longer
/// than a Windows command line (32 767 characters, os error 206) still runs.
#[test]
fn run_reads_arguments_from_a_file() {
    let proj = tmp("args-file.ecproj");
    let p = proj.to_str().unwrap();
    let mut lines = vec!["comp.new".to_string(), json!({"name": "A", "width": 64, "height": 64}).to_string()];
    for i in 0..400 {
        lines.push("layer.newSolid".into());
        lines.push(json!({"width": 8, "height": 8, "name": format!("Solid with a long name to pass the limit {i:04}")}).to_string());
        lines.push(String::new());
    }
    let text = lines.join("\n");
    assert!(text.len() > 32_767);
    let file = tmp("args-file.txt");
    std::fs::write(&file, text).unwrap();
    let v = ok_json(&["run", "--args-file", file.to_str().unwrap(), "--empty", "--save-as", p]);
    assert_eq!(v["result"].as_array().map(Vec::len), Some(401), "{v}");
    let out = bin().args(["run", "--args-file", "no/such/file.txt", "--empty"]).output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("--args-file no/such/file.txt"));
}

/// Run with `stdin` piped in; returns (exit code, stdout, stderr).
fn run_with_stdin(args: &[&str], stdin: &str) -> (i32, String, String) {
    let mut child = bin().args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    // The child may exit before it has read all of standard input (the usage-error cases below
    // exit with code 2 without draining stdin), so a broken pipe while writing is that early
    // exit, not a failure of this helper; the assertions on the returned output still hold.
    let mut stdin_pipe = child.stdin.take().unwrap();
    if let Err(err) = stdin_pipe.write_all(stdin.as_bytes()) {
        assert_eq!(err.kind(), std::io::ErrorKind::BrokenPipe, "writing the child's standard input: {err}");
    }
    drop(stdin_pipe);
    let out = child.wait_with_output().unwrap();
    (out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned())
}

/// `run --commands FILE|-` (#2251) reads `{"command", "params"}` steps from a JSON array or JSON
/// Lines, from a file or standard input, and runs them as the same positional pairs would: after
/// the pairs, so a generated list can follow a hand-written prefix. One command whose params are
/// over Linux's 128 KiB per-argument limit goes through.
#[test]
fn run_reads_commands_from_a_file_or_stdin() {
    let steps = [
        ("comp.new", json!({"name": "A", "width": 64, "height": 64})),
        ("layer.newSolid", json!({"width": 8, "height": 8, "name": "One"})),
        ("layer.newSolid", json!({"width": 8, "height": 8, "name": "Two"})),
        ("project.summary", json!({})),
    ];
    let pairs: Vec<String> = steps.iter().flat_map(|(id, p)| [id.to_string(), p.to_string()]).collect();
    let pairs: Vec<&str> = pairs.iter().map(String::as_str).collect();
    let expected = ok_json(&[&["run", "--empty"][..], &pairs[..]].concat());
    let layers = |v: &Value| v[3]["result"]["items"][0]["layers"].as_u64();
    assert_eq!(layers(&expected), Some(2), "{expected}");

    let objects: Vec<Value> = steps.iter().map(|(id, p)| json!({"command": id, "params": p})).collect();
    let array = tmp("commands.json");
    std::fs::write(&array, serde_json::to_string_pretty(&objects).unwrap()).unwrap();
    assert_eq!(ok_json(&["run", "--commands", array.to_str().unwrap(), "--empty"]), expected);

    let lines: String = objects.iter().map(|o| format!("{o}\n\n")).collect();
    let (code, out, err) = run_with_stdin(&["run", "--commands", "-", "--empty", "--json"], &lines);
    assert_eq!(code, 0, "{err}");
    assert_eq!(serde_json::from_str::<Value>(&out).unwrap(), expected);

    // Positional pairs first, then the file.
    let rest = tmp("commands-rest.jsonl");
    std::fs::write(&rest, objects[1..].iter().map(|o| format!("{o}\n")).collect::<String>()).unwrap();
    assert_eq!(ok_json(&[&["run", "--empty", "--commands", rest.to_str().unwrap()][..], &pairs[..2]].concat()), expected);

    let name = "n".repeat(140 * 1024);
    let big = tmp("commands-big.jsonl");
    std::fs::write(&big, format!("{}\n{}\n", json!({"command": "comp.new", "params": {"name": name}}), json!({"command": "project.summary"}))).unwrap();
    let v = ok_json(&["run", "--commands", big.to_str().unwrap(), "--empty"]);
    assert_eq!(v[1]["result"]["items"][0]["name"].as_str().map(str::len), Some(name.len()));

    for (input, args, error) in [
        ("", &["run", "--commands", "-", "--empty"][..], "--commands -: no commands"),
        (
            "{\"command\":\"project.summary\"}\n{\"command\":\"x\",\"param\":{}}\n",
            &["run", "project.summary", "{}", "--commands", "-", "--empty"],
            "step 2 (line 2): unknown key `param`",
        ),
        ("[{\"command\":\"project.summary\"}, {\"params\":{}}]", &["run", "--commands", "-", "--empty"], "step 1 (entry 2): no `command`"),
        ("{}", &["run", "--commands", "-", "--commands", "-", "--empty"], "standard input is read once"),
    ] {
        let (code, out, err) = run_with_stdin(args, input);
        assert_eq!(code, 2, "{input:?}: {err}");
        assert!(err.contains(error), "{input:?}: {err}");
        assert!(out.is_empty(), "{input:?}: nothing ran");
    }
    // An empty list after positional pairs is no error: there is still something to run.
    let (code, _, err) = run_with_stdin(&["run", "project.summary", "--commands", "-", "--empty"], "");
    assert_eq!(code, 0, "{err}");
    // A step that fails when it runs is named by its index too.
    let (code, out, err) = run_with_stdin(&["run", "--commands", "-", "--empty", "--json"], "{\"command\":\"project.summary\"}\n{\"command\":\"no.such\"}\n");
    assert_eq!(code, 1, "{err}");
    let e = serde_json::from_str::<Value>(&out).unwrap()["error"].as_str().map(String::from).unwrap_or_default();
    assert!(e.starts_with("no.such: ") && e.ends_with(" (step 1)"), "{e}");
}

#[test]
fn render_frame_writes_png() {
    let out = tmp("f.png");
    let o = out.to_str().unwrap();
    let v = ok_json(&["render-frame", "--time", "1", "--max-side", "240", "--out", o]);
    assert_eq!(v["width"], 240);
    assert_eq!(v["height"], 135);
    let png = std::fs::read(&out).unwrap();
    assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
    let v = ok_json(&["render-frame", "--frame", "15", "--scale", "0.125", "--out", o]);
    assert_eq!(v["width"], 240);
    assert!((v["time"].as_f64().unwrap() - 0.5).abs() < 0.02, "{v}");
}

/// A project with a comp 'Broken' (a Position expression that throws) and a comp 'Clean'.
fn broken_expression_project(name: &str) -> PathBuf {
    let proj = tmp(name);
    let jsx = tmp(&format!("{name}.jsx"));
    std::fs::write(
        &jsx,
        "var c = app.project.items.addComp('Broken', 160, 90, 1, 1, 24);
var s = c.layers.addSolid([1, 0, 0], 'Red', 160, 90, 1);
s.property('Position').expression = '[80, nope + 1]';
app.project.items.addComp('Clean', 160, 90, 1, 1, 24).layers.addSolid([0, 0, 1], 'Blue', 160, 90, 1);",
    )
    .unwrap();
    let out = bin().args(["script", jsx.to_str().unwrap(), "--save-as", proj.to_str().unwrap()]).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    proj
}

/// A failing expression doesn't fail `script`, but a successful script names every failing
/// expression it leaves in the project on stderr and in its JSON, however it saved (#3444).
#[test]
fn script_reports_expression_errors() {
    let jsx = tmp("script-expr-errors.jsx");
    std::fs::write(&jsx, "app.project.items.addComp('Broken', 160, 90, 1, 1, 24).layers.addSolid([1, 0, 0], 'Red', 160, 90, 1).property('Position').expression = '[80, nope + 1]';
app.project.items.addComp('Clean', 160, 90, 1, 1, 24);").unwrap();
    let saved = tmp("script-expr-errors.ecproj");
    let out = bin().args(["script", jsx.to_str().unwrap(), "--save-as", saved.to_str().unwrap(), "--json"]).output().unwrap();
    assert!(out.status.success(), "a failing expression doesn't fail the script");
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    let errors = v["expressionErrors"].as_array().unwrap_or_else(|| panic!("no expressionErrors: {v}"));
    assert_eq!(errors.len(), 1, "only 'Broken' fails: {v}");
    assert!(errors[0].as_str().unwrap().contains("comp 'Broken'"), "{v}");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("warning: expression error:") && err.contains("comp 'Broken'"), "{err}");

    // A script that saves through app.project.save(), without --save, is checked too.
    let out = bin()
        .args([
            "script",
            "--project",
            saved.to_str().unwrap(),
            "--eval",
            "var c; for (var i = 1; i <= app.project.numItems; i++) if (app.project.item(i).name == 'Clean') c = app.project.item(i); c.layers.addSolid([0, 0, 1], 'Blue', 160, 90, 1).property('Opacity').expression = 'nope'; app.project.save();",
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("comp 'Broken'") && err.contains("comp 'Clean'"), "{err}");

    // A failing script is reported as such, without the check: the project still holds failing
    // expressions, so a check that ran would show up here.
    let out = bin().args(["script", "--project", saved.to_str().unwrap(), "--eval", "nope()"]).output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!err.contains("expression error") && !err.contains("could not check"), "{err}");

    let v = ok_json(&["script", "--empty", "--eval", "app.project.items.addComp('Clean', 160, 90, 1, 1, 24);"]);
    assert!(v.get("expressionErrors").is_none(), "{v}");
}

/// A failing expression doesn't fail `render-frame` or `render`, but both name it on stderr and
/// in their JSON, as the app's error bar does (#3444). A clean comp reports nothing.
#[test]
fn render_reports_expression_errors() {
    let proj = broken_expression_project("render-expr-errors.ecproj");
    let p = proj.to_str().unwrap();

    let png = tmp("render-expr-errors.png");
    let out = bin().args(["render-frame", "--project", p, "--comp", "Broken", "--out", png.to_str().unwrap(), "--json"]).output().unwrap();
    assert!(out.status.success(), "a failing expression doesn't fail the render");
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    let errors = v["expressionErrors"].as_array().unwrap_or_else(|| panic!("no expressionErrors: {v}"));
    assert_eq!(errors.len(), 1, "{v}");
    assert!(errors[0].as_str().unwrap().contains("nope") && errors[0].as_str().unwrap().contains("'Red'"), "{v}");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("warning: expression error:") && err.contains("nope"), "{err}");

    let v = ok_json(&["render-frame", "--project", p, "--comp", "Clean", "--out", png.to_str().unwrap()]);
    assert!(v.get("expressionErrors").is_none(), "{v}");

    let gif = tmp("render-expr-errors.gif");
    let out = bin()
        .args(["render", "--project", p, "--comp", "Broken", "--format", "gif", "--end", "0.1", "--out", gif.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(v["rendered"][0]["expressionErrors"][0].as_str().is_some_and(|e| e.contains("nope")), "{v}");
    assert_eq!(String::from_utf8_lossy(&out.stderr).matches("warning: expression error:").count(), 1);
}

/// `render` checks the first frame it outputs, which starts on the frame grid: a 24 fps comp
/// rendered from 0.01 s starts at 1/24 s, not at 0.01 s.
#[test]
fn render_checks_its_first_output_frame() {
    let proj = tmp("render-first-frame.ecproj");
    let jsx = tmp("render-first-frame.jsx");
    std::fs::write(
        &jsx,
        "app.project.items.addComp('Late', 160, 90, 1, 1, 24).layers.addSolid([1, 0, 0], 'Red', 160, 90, 1).property('Opacity').expression = 'time > 0.02 ? nope : 100';
app.project.items.addComp('Early', 160, 90, 1, 1, 24).layers.addSolid([0, 0, 1], 'Blue', 160, 90, 1).property('Opacity').expression = 'time < 0.02 ? nope : 100';",
    )
    .unwrap();
    let out = bin().args(["script", jsx.to_str().unwrap(), "--save-as", proj.to_str().unwrap()]).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let gif = tmp("render-first-frame.gif");
    let render = |comp: &str| {
        let args = [
            "render",
            "--project",
            proj.to_str().unwrap(),
            "--comp",
            comp,
            "--format",
            "gif",
            "--start",
            "0.01",
            "--end",
            "0.05",
            "--out",
            gif.to_str().unwrap(),
        ];
        ok_json(&args)
    };
    let v = render("Late");
    assert!(v["rendered"][0]["expressionErrors"][0].as_str().is_some_and(|e| e.contains("nope")), "fails on the first output frame: {v}");
    let v = render("Early");
    assert!(v["rendered"][0].get("expressionErrors").is_none(), "no output frame is before 0.02 s: {v}");
}

/// `--no-expr-check` skips the expression check of `script`, `render-frame` and `render`: no
/// warning, no `expressionErrors`, no evaluation, and the same exit code and output otherwise.
#[test]
fn no_expr_check_skips_the_expression_check() {
    let proj = broken_expression_project("no-expr-check.ecproj");
    let p = proj.to_str().unwrap();
    let silent = |out: &std::process::Output| {
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{err}");
        assert!(!err.contains("expression error") && !err.contains("could not check"), "{err}");
        assert!(!String::from_utf8_lossy(&out.stdout).contains("expressionErrors"), "{}", String::from_utf8_lossy(&out.stdout));
    };

    let png = tmp("no-expr-check.png");
    // The same render warns without the flag (the case the flag turns off).
    let out = bin().args(["render-frame", "--project", p, "--comp", "Broken", "--out", png.to_str().unwrap(), "--json"]).output().unwrap();
    assert!(String::from_utf8_lossy(&out.stderr).contains("warning: expression error:"));
    let out = bin().args(["render-frame", "--project", p, "--comp", "Broken", "--out", png.to_str().unwrap(), "--json", "--no-expr-check"]).output().unwrap();
    silent(&out);
    assert_eq!(serde_json::from_slice::<Value>(&out.stdout).unwrap()["width"], 160);

    let gif = tmp("no-expr-check.gif");
    let out = bin()
        .args(["render", "--project", p, "--comp", "Broken", "--format", "gif", "--end", "0.1", "--out", gif.to_str().unwrap(), "--json", "--no-expr-check"])
        .output()
        .unwrap();
    silent(&out);
    assert!(gif.exists());

    let out = bin().args(["script", "--project", p, "--eval", "1 + 1", "--json", "--no-expr-check"]).output().unwrap();
    silent(&out);
    let out = bin().args(["script", "--project", p, "--eval", "1 + 1", "--json"]).output().unwrap();
    assert!(String::from_utf8_lossy(&out.stderr).contains("warning: expression error:"));
}

#[test]
fn render_frame_reports_when_object_matte_needs_refreezing() {
    use effectcraft_engine::Session;
    use effectcraft_engine::effects::{flatten_params, object_matte, roto};
    use effectcraft_engine::keyframe::Value as PropertyValue;
    use effectcraft_engine::project::LayerId;

    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "Matte", "width": 24, "height": 18, "frameRate": 25, "duration": 1})).unwrap();
    let comp = s.active_comp_id().unwrap();
    let layer = LayerId(s.execute("layer.newSolid", json!({"name": "Source", "color": "#ff0000"})).unwrap()["layer"].as_u64().unwrap());
    let effect = s.execute("objectMatte.apply", json!({"layer": layer.0, "point": [12, 9], "frame": 0})).unwrap()["effect"].as_u64().unwrap();
    let g = s.active_comp().unwrap().layer(layer).unwrap().props.find_group(effect).unwrap();
    let params = flatten_params(g, &mut |p| p.value.clone());
    let mut cache = roto::FrozenCache { key: object_matte::frozen_key(&params, [24.0, 18.0], 25.0, None), size: [24, 18], ..Default::default() };
    cache.frames.insert(0, roto::freeze_frame(&[1.0; 24 * 18], &[]));
    let g = std::sync::Arc::make_mut(&mut s.project).comp_mut(comp).unwrap().layer_mut(layer).unwrap().props.find_group_mut(effect).unwrap();
    g.get_mut(roto::FROZEN).unwrap().value = PropertyValue::Str(cache.to_json());

    let project = tmp("object-matte-refreeze.ecproj");
    let png = tmp("object-matte-refreeze.png");
    let config = tmp("object-matte-refreeze-config");
    let path = project.to_str().unwrap();
    let warning = "Object Matte is using a live matte";
    let render = |frame: &str| {
        let out = bin()
            .env("EFFECTCRAFT_CONFIG_DIR", &config)
            .env("RUST_LOG", "warn")
            .args(["render-frame", path, "--frame", frame, "--transparent", "--out", png.to_str().unwrap()])
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{stderr}");
        stderr.contains(warning)
    };
    s.execute("file.saveAs", json!({"path": path})).unwrap();
    assert!(!render("0"), "a matching freeze does not warn");
    assert!(!render("1"), "a missing frame does not make the freeze stale");

    s.execute("prop.set", json!({"layer": layer.0, "path": "effects/#1/objectMatte/feather", "value": 1})).unwrap();
    s.execute("file.save", json!({})).unwrap();
    assert!(render("0"), "an edit to Feather should warn that the saved matte cannot be used");
    let params = json!({"layer": layer.0, "effect": effect}).to_string();
    let status = ok_json(&["exec", "objectMatte.status", &params, path]);
    assert_eq!(status["frozen"], true, "the saved payload is still present");
    assert_eq!(status["needsRefreeze"], true);
    assert_eq!(status["animatedMismatch"], false);

    // Every command that hands out a frame reports it, once per command. A layered frame export
    // renders the composite and then each layer alone: still one warning for the whole export.
    for (command, file) in
        [("comp.saveFrameAs", "refreeze-frame.png"), ("comp.copyFrame", ""), ("comp.saveFrameAsPsd", "refreeze.psd"), ("comp.saveFrameAsExr", "refreeze.exr")]
    {
        let params = if file.is_empty() { json!({"time": 0}) } else { json!({"path": tmp(file), "time": 0}) }.to_string();
        let out = bin().env("EFFECTCRAFT_CONFIG_DIR", &config).env("RUST_LOG", "warn").args(["exec", command, &params, path]).output().unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{command}: {stderr}");
        assert_eq!(stderr.matches(warning).count(), 1, "{command}: {stderr}");
    }

    // Two jobs render the same frames with a shared layer cache. Each reports the fallback
    // once, even when the next job reuses those pixels or an item has two output modules.
    for name in ["refreeze-one.png", "refreeze-two.png"] {
        s.execute("renderQueue.add", json!({"output": tmp(name), "format": "png", "start": 0.0, "end": 0.12})).unwrap();
    }
    s.execute("render.addOutputModule", json!({"index": 1, "format": "png", "output": tmp("refreeze-one-extra.png")})).unwrap();
    s.execute("file.save", json!({})).unwrap();
    let out = bin().env("EFFECTCRAFT_CONFIG_DIR", &config).env("RUST_LOG", "warn").args(["render", "--queue", "--project", path]).output().unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    assert_eq!(stderr.matches(warning).count(), 2, "{stderr}");
}

#[test]
fn render_errors_name_the_cli_command_and_keep_the_format_choices() {
    let out = tmp("bad-format.mp4");
    let args = ["render", "--demo", "--format", "bogus", "--out", out.to_str().unwrap()];
    let (code, result) = run_json(&args);
    assert_eq!(code, 1);
    let message = result["error"].as_str().unwrap();
    assert_eq!(message, "render: invalid parameters: format: h264|hevc|av1|prores|uncompressed|webm|png|jpeg|tiff|exr|tga|gif|wav|aiff");
    let plain = bin().env_remove("EFFECTCRAFT_HELPERS").args(args).output().unwrap();
    assert_eq!(plain.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&plain.stderr);
    assert_eq!(stderr.trim(), format!("effectcraft-cli {message}"));

    // Unrelated parameter errors keep the original engine diagnostic.
    let (code, other) = run_json(&["render", "--demo", "--channels", "bogus", "--out", out.to_str().unwrap()]);
    assert_eq!(code, 1);
    assert_eq!(other["error"], "invalid parameters for `renderQueue.add`: channels: rgb|rgba|alpha");
}

#[test]
fn errors_are_json() {
    let (code, v) = run_json(&["exec", "no.such.command", "--empty"]);
    assert_eq!(code, 1);
    assert!(v["error"].as_str().unwrap().contains("unknown command"));
    let (code, v) = run_json(&["exec", "layer.select", r#"{"index":2}"#]);
    assert_eq!(code, 1);
    assert!(v["error"].as_str().unwrap().contains("accepted: layers, add, toggle"), "{v}");
    let (code, v) = run_json(&["get", "-", "#99", "transform/opacity"]);
    assert_eq!(code, 1);
    assert!(v["error"].is_string());
    let out = bin().args(["get", "only-one-arg"]).output().unwrap();
    assert_eq!(out.status.code(), Some(2));
}

/// An unknown option is a usage error (exit 2) naming it, before anything runs: the command
/// doesn't run with defaults, and a misspelt option's value isn't opened as the project (#168).
#[test]
fn unknown_options_are_usage_errors() {
    let png = tmp("bogus.png");
    let o = png.to_str().unwrap();
    for (args, named) in [
        (&["exec", "comp.new", "--bogus", "--empty", "--json"][..], "`--bogus`"),
        (&["render-frame", "--bogusflag", "--out", o, "--json"], "`--bogusflag`"),
        (&["exec", "comp.new", "--empty", "--saveas", "z.ecproj", "--json"], "`--saveas`"),
    ] {
        let out = bin().args(args).output().unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{args:?}: {err}");
        assert!(err.contains(&format!("unknown option {named}")), "{args:?}: {err}");
        assert!(out.stdout.is_empty(), "{args:?}: nothing ran");
    }
    assert!(!png.exists(), "render-frame didn't render");
    // `--transparent` (silently ignored before) keeps the frame's alpha.
    let proj = tmp("transparent.ecproj");
    let p = proj.to_str().unwrap();
    ok_json(&["run", "comp.new", r#"{"name":"T","width":32,"height":32}"#, "layer.newSolid", r#"{"width":8,"height":8}"#, "--empty", "--save-as", p]);
    for (flag, alpha) in [(None, 255), (Some("--transparent"), 0)] {
        ok_json(&[&["render-frame", p, "--out", o][..], flag.as_slice()].concat());
        assert_eq!(image::open(&png).unwrap().to_rgba8().get_pixel(0, 0)[3], alpha, "{flag:?}");
    }
}

/// The desktop Nightly profile flags belong to the Launcher and the GUI: the headless CLI refuses
/// both spellings (and their `=` forms) as a usage error before anything runs.
#[test]
fn the_desktop_nightly_profile_flags_are_refused() {
    for args in [
        &["info", "--launch-profile", "nightly-v1", "--profile-root", "/somewhere", "--json"][..],
        &["info", "--launch-profile=nightly-v1", "--json"],
        &["render-frame", "--profile-root=/somewhere", "--out", "x.png"],
        &["--launch-profile", "nightly-v1", "--version"],
    ] {
        let out = bin().args(args).output().unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{args:?}: {err}");
        assert!(err.contains("has no launch profile"), "{args:?}: {err}");
        assert!(out.stdout.is_empty(), "{args:?}: nothing ran");
    }
}

/// An argument that is not Unicode (a Latin-1 file name on Linux) is a usage error (exit 2)
/// naming it, before anything runs: `std::env::args` panicked on one (exit 101).
#[cfg(unix)]
#[test]
fn non_unicode_arguments_are_usage_errors() {
    use std::os::unix::ffi::OsStrExt;
    let name = std::ffi::OsStr::from_bytes(b"caf\xe9.png");
    let out = bin().args(["render-frame", "--out"]).arg(name).output().unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{err}");
    assert!(err.contains("argument `caf\u{fffd}.png` is not valid Unicode"), "{err}");
    assert!(!err.contains("panicked"), "{err}");
    assert!(out.stdout.is_empty(), "nothing ran");
}

/// A reader that closes stdout before the CLI writes (`| head`) is not a crash: the command
/// still does its work and exits 0, without a panic (#167).
#[test]
fn a_closed_stdout_is_not_a_crash() {
    let proj = tmp("closed-stdout.ecproj");
    let p = proj.to_str().unwrap();
    for args in [&["info", "--json"][..], &["exec", "--list"], &["run", "comp.new", r#"{"name":"Piped"}"#, "project.summary", "--empty", "--save-as", p]] {
        let mut child = bin().args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        drop(child.stdout.take());
        let out = child.wait_with_output().unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(0), "{args:?}: {err}");
        assert!(!err.contains("panicked"), "{args:?}: {err}");
    }
    assert!(std::fs::read_to_string(&proj).unwrap().contains("Piped"), "the sequence ran to the end and saved");
    // The MCP server ends quietly when its client closes stdout.
    let mut child = bin().arg("mcp").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    drop(child.stdout.take());
    {
        let mut stdin = child.stdin.take().unwrap();
        let _ = writeln!(stdin, "{}", json!({"jsonrpc": "2.0", "id": 1, "method": "ping"}));
    }
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
}

#[test]
fn mcp_over_stdio() {
    let mut child = bin().args(["mcp", "--demo"]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap();
    let msgs = [
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "test", "version": "0"}}}),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
        json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "get_property", "arguments": {"layer": "#1", "path": "transform/opacity"}}}),
        json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": "render_frame", "arguments": {"max_side": 64}}}),
    ];
    {
        let mut stdin = child.stdin.take().unwrap();
        for m in &msgs {
            writeln!(stdin, "{m}").unwrap();
        }
    } // EOF ends the server.
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let replies: Vec<Value> = String::from_utf8(out.stdout).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(replies.len(), 4, "one reply per request, none for the notification");
    assert_eq!(replies[0]["result"]["serverInfo"]["name"], "effectcraft");
    assert!(replies[1]["result"]["tools"].as_array().unwrap().len() >= 13);
    assert_eq!(replies[2]["result"]["isError"], false, "{}", replies[2]);
    assert_eq!(replies[3]["result"]["content"][0]["type"], "image");
}

#[test]
fn script_file_and_eval() {
    let proj = tmp("scripted.ecproj");
    let p = proj.to_str().unwrap();
    let jsx = tmp("build.jsx");
    std::fs::write(
        &jsx,
        "app.beginUndoGroup('Build');\nvar c = app.project.items.addComp('FromJsx', 160, 90, 1, 2, 24);\nc.layers.addSolid([1, 0, 0], 'Red', 160, 90, 1);\napp.endUndoGroup();\nwriteLn('built ' + c.name);\nc.numLayers",
    )
    .unwrap();
    let v = ok_json(&["script", jsx.to_str().unwrap(), "--save-as", p]);
    assert_eq!(v["ok"], json!(true), "{v}");
    assert_eq!(v["result"], json!(1));
    assert_eq!(v["output"], json!("built FromJsx"));
    assert_eq!(v["saved"], p);
    // Run against the saved project (positional), plain output.
    let out = bin().args(["script", "--eval", "app.project.item(1).name + ' has ' + app.project.item(1).numLayers", p]).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "\"FromJsx has 1\"");
    // Errors: exit 1 with file:line:col.
    let bad = tmp("bad.jsx");
    std::fs::write(&bad, "var a = 1;\n\nmissingFunction();\n").unwrap();
    let out = bin().args(["script", bad.to_str().unwrap()]).output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("bad.jsx:3:1") && err.contains("missingFunction"), "{err}");
    let (code, v) = run_json(&["script", "--eval", "\nnope()"]);
    assert_eq!(code, 1);
    assert_eq!(v["error"]["line"], json!(2));
    // A compiled .jsxbin script is reported as unsupported, not as a SyntaxError (#176).
    let bin_script = tmp("compiled.jsxbin");
    std::fs::write(&bin_script, "@JSXBIN@ES@2.0@MyBbyBn0ABJAnAEjzFjBjMjFjSjUBfRBFeFjIjFjMjMjPff0DzACByB\n").unwrap();
    let out = bin().args(["script", bin_script.to_str().unwrap()]).output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains(".jsxbin scripts are not supported: run the .jsx source") && !err.contains("SyntaxError"), "{err}");
}

/// A save through a symlink edits the file the link points to, and the link stays (#2873).
#[cfg(unix)]
#[test]
fn a_save_through_a_symlink_edits_the_file_it_points_to() {
    let real = tmp("through-link.ecproj");
    let r = real.to_str().unwrap();
    ok_json(&["exec", "project.newFolder", r#"{"name":"start"}"#, "--empty", "--save-as", r]);
    let link = tmp("through-link-alias.ecproj");
    let _ = std::fs::remove_file(&link);
    std::os::unix::fs::symlink("through-link.ecproj", &link).unwrap();
    let l = link.to_str().unwrap();
    ok_json(&["exec", "project.newFolder", r#"{"name":"via-save"}"#, "--project", l, "--save"]);
    ok_json(&["exec", "project.newFolder", r#"{"name":"via-save-as"}"#, "--project", l, "--save-as", l]);
    assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink(), "the save replaced the link");
    let saved = std::fs::read_to_string(&real).unwrap();
    for name in ["via-save", "via-save-as"] {
        assert!(saved.contains(&format!("\"{name}\"")), "{r} lost {name}");
    }
}

/// `render --out` (#300): a relative path is relative to the working directory like `--project`,
/// not to the project's folder (which doubled a path that already named it).
#[test]
fn render_out_is_relative_to_the_working_directory() {
    let root = tmp("render-out");
    let _ = std::fs::remove_dir_all(&root);
    let (proj, elsewhere) = (root.join("proj"), root.join("elsewhere"));
    std::fs::create_dir_all(&proj).unwrap();
    std::fs::create_dir_all(&elsewhere).unwrap();
    // current_dir resolves aliases such as macOS /var -> /private/var.
    let root = canonical(&root).unwrap();
    let (proj, elsewhere) = (root.join("proj"), root.join("elsewhere"));
    let project = proj.join("x.ecproj");
    let p = project.to_str().unwrap();
    ok_json(&[
        "run",
        "comp.new",
        r#"{"name":"T","width":64,"height":36,"duration":1}"#,
        "layer.newSolid",
        r#"{"width":64,"height":36}"#,
        "--empty",
        "--save-as",
        p,
    ]);
    assert!(project.exists());
    let render = |cwd: &std::path::Path, project: &str, out: &str| {
        let o = bin()
            .current_dir(cwd)
            .args(["render", "--project", project, "--format", "gif", "--start", "0", "--end", "0.1", "--resolution", "quarter", "--out", out, "--json"])
            .output()
            .unwrap();
        assert!(o.status.success(), "{out}: {}", String::from_utf8_lossy(&o.stderr));
        let v: Value = serde_json::from_slice(&o.stdout).unwrap();
        PathBuf::from(v["rendered"][0]["output"].as_str().unwrap())
    };
    // A path that already names the project folder is not doubled.
    let done = render(&root, "proj/x.ecproj", "proj/out/d.gif");
    assert_eq!(done, root.join("proj/out/d.gif"));
    assert!(done.exists() && !proj.join("proj").exists());
    // Another working directory: the file lands there, not beside the project.
    let done = render(&elsewhere, project.to_str().unwrap(), "out/card.gif");
    assert_eq!(done, elsewhere.join("out/card.gif"));
    assert!(done.exists() && !proj.join("out/card.gif").exists());
    // `./f.gif` too.
    assert_eq!(render(&elsewhere, project.to_str().unwrap(), "./f.gif"), elsewhere.join("./f.gif"));
    // An absolute path is unchanged.
    let abs = root.join("abs.gif");
    assert_eq!(render(&elsewhere, project.to_str().unwrap(), abs.to_str().unwrap()), abs);
    assert!(abs.exists());
    let _ = std::fs::remove_dir_all(&root);
}

/// #1743: `render-frame --out` writes a PNG to the path it is given, and never over footage or
/// the project file.
#[test]
fn render_frame_never_writes_over_footage_or_the_project() {
    let root = tmp("render-frame-overwrite");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let (clip, project) = (root.join("clip.png"), root.join("p.ecproj"));
    let (c, p) = (clip.to_str().unwrap(), project.to_str().unwrap());
    // A real PNG to import: a frame of the demo project.
    ok_json(&["render-frame", "--max-side", "64", "--out", c]);
    let imported = json!({"paths": [c]}).to_string();
    ok_json(&["run", "file.import", &imported, "comp.new", r#"{"name":"T","width":64,"height":36,"duration":1}"#, "--empty", "--save-as", p]);
    let (footage, saved) = (std::fs::read(&clip).unwrap(), std::fs::read(&project).unwrap());
    for (out, what) in [(c, "footage"), (p, "project")] {
        let (code, v) = run_json(&["render-frame", "--project", p, "--out", out]);
        assert_eq!(code, 1, "{what}: {v}");
        let error = v["error"].as_str().unwrap();
        assert!(error.contains(out) && error.contains(what), "{what}: {v}");
    }
    assert_eq!(std::fs::read(&clip).unwrap(), footage, "the footage is as it was");
    assert_eq!(std::fs::read(&project).unwrap(), saved, "the project file is as it was");
    // Anywhere else it writes.
    let free = root.join("frame.png");
    ok_json(&["render-frame", "--project", p, "--out", free.to_str().unwrap()]);
    assert_eq!(&std::fs::read(&free).unwrap()[..8], b"\x89PNG\r\n\x1a\n");
    let _ = std::fs::remove_dir_all(&root);
}

/// #4365: `render` fails when the footage its composition uses is gone, instead of writing a
/// file without it; `--allow-missing` renders it anyway.
#[test]
fn render_fails_for_missing_footage_unless_allowed() {
    let root = tmp("render-missing-footage");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let (clip, project, out) = (root.join("clip.png"), root.join("p.ecproj"), root.join("out.gif"));
    let (c, p, o) = (clip.to_str().unwrap(), project.to_str().unwrap(), out.to_str().unwrap());
    ok_json(&["render-frame", "--max-side", "64", "--out", c]);
    let imported = json!({"paths": [c]}).to_string();
    ok_json(&["run", "file.import", &imported, "comp.new", r#"{"name":"T","width":64,"height":36,"duration":1}"#, "--empty", "--save-as", p]);
    let summary = ok_json(&["exec", "project.summary", "--project", p]);
    let footage = summary["items"].as_array().unwrap().iter().find(|i| i["name"] == "clip.png").unwrap()["id"].as_u64().unwrap();
    ok_json(&["run", "layer.addItem", &json!({"comp": "T", "item": footage}).to_string(), "--project", p, "--save"]);
    std::fs::remove_file(&clip).unwrap();
    let render = |extra: &[&str]| {
        run_json(&[&["render", "--project", p, "--format", "gif", "--start", "0", "--end", "0.1", "--resolution", "quarter", "--out", o][..], extra].concat())
    };
    let (code, v) = render(&[]);
    assert_eq!(code, 1, "{v}");
    let error = v["error"].as_str().unwrap();
    assert!(error.contains("clip.png") && error.contains("is missing") && error.contains("allowMissing"), "{v}");
    assert!(!out.exists(), "nothing was rendered");
    let (code, v) = render(&["--allow-missing"]);
    assert_eq!(code, 0, "{v}");
    assert!(out.exists());
    let _ = std::fs::remove_dir_all(&root);
}

/// Two queue items on one file are refused by the render before anything is written, with the
/// file as it was.
#[test]
fn render_refuses_two_items_on_one_file() {
    let root = tmp("render-clash");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let out = root.join("clash.mp4");
    std::fs::write(&out, b"EARLIER").unwrap();
    let project = root.join("p.ecproj");
    let p = project.to_str().unwrap();
    let add = json!({"output": out.to_str().unwrap()}).to_string();
    ok_json(&[
        "run",
        "comp.new",
        r#"{"name":"T","width":64,"height":36,"duration":1}"#,
        "renderQueue.add",
        &add,
        "renderQueue.add",
        &add,
        "--empty",
        "--save-as",
        p,
    ]);
    let (code, v) = run_json(&["render", "--queue", "--project", p]);
    assert_eq!(code, 1, "{v}");
    let error = v["error"].as_str().unwrap();
    assert!(error.contains("#1") && error.contains("#2") && error.contains("clash.mp4"), "{v}");
    assert_eq!(std::fs::read(&out).unwrap(), b"EARLIER");
    let _ = std::fs::remove_dir_all(&root);
}

/// A real stdio client: each edit's reply is read before disconnecting or killing the server.
struct McpChild {
    child: std::process::Child,
    output: BufReader<std::process::ChildStdout>,
}

impl McpChild {
    fn start(config: &std::path::Path, autosave: bool) -> Self {
        let mut command = bin();
        // The test saves its project in the settings folder: a session without a window saves
        // only into a write root.
        command
            .arg("mcp")
            .arg("--automation-write-root")
            .arg(config)
            .env("EFFECTCRAFT_CONFIG_DIR", config)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if autosave {
            command.arg("--autosave");
        }
        let mut child = command.spawn().unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        Self { child, output }
    }
    fn rpc(&mut self, method: &str, params: Value) -> Value {
        writeln!(self.child.stdin.as_mut().unwrap(), "{}", json!({"jsonrpc":"2.0", "id":1, "method":method, "params":params})).unwrap();
        let mut line = String::new();
        assert!(self.output.read_line(&mut line).unwrap() > 0, "server exited without replying");
        let reply: Value = serde_json::from_str(&line).unwrap();
        assert!(reply.get("error").is_none(), "{reply}");
        reply["result"].clone()
    }
    fn tool(&mut self, name: &str, arguments: Value) -> Value {
        let result = self.rpc("tools/call", json!({"name":name,"arguments":arguments}));
        assert_eq!(result["isError"], false, "{result}");
        serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap()
    }
    fn kill(&mut self) {
        self.child.kill().unwrap();
        self.child.wait().unwrap();
    }
    fn eof(&mut self) {
        drop(self.child.stdin.take());
        assert!(self.child.wait().unwrap().success());
    }
}

impl Drop for McpChild {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn mcp_config(name: &str) -> PathBuf {
    let dir = tmp(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn mcp_autosave_survives_kill_and_restart_without_touching_desktop_settings() {
    let config = mcp_config("mcp-kill");
    let prefs = r#"{"autoSave":{"enabled":false,"maxVersions":2,"intervalMinutes":20}}"#;
    std::fs::write(config.join("prefs.json"), prefs).unwrap();
    std::fs::write(config.join("shortcuts.json"), "{}").unwrap();
    std::fs::write(config.join("session.lock"), "desktop sentinel").unwrap();
    let mut first = McpChild::start(&config, true);
    first.rpc("initialize", json!({}));
    first.tool("execute_command", json!({"command":"comp.new","params":{"name":"Survives restart","width":320,"height":180}}));
    first.tool("execute_command", json!({"command":"layer.newText","params":{"text":"Unsaved title"}}));
    assert_eq!(first.tool("execute_command", json!({"command":"prefs.get","params":{"key":"autoSave.enabled"}})), false);
    let status = first.tool("get_project", json!({}))["autosave"].clone();
    let path = status["latestPath"].as_str().unwrap();
    first.kill(); // SIGKILL: there is no opportunity to save at EOF.
    let folder = std::path::Path::new(status["folder"].as_str().unwrap());
    assert_eq!(effectcraft_engine::autosave::existing(folder, "Untitled Project").len(), 2, "loaded maxVersions is respected");
    let manifest: Value = serde_json::from_str(&std::fs::read_to_string(folder.join("session.json")).unwrap()).unwrap();
    assert_eq!(manifest["dirty"], true);
    assert_eq!(manifest["ended"], false);
    let mut restarted = McpChild::start(&config, true);
    let init = restarted.rpc("initialize", json!({}));
    // The instructions carry the auto-save state as JSON, where a Windows path's backslashes
    // are escaped.
    assert!(init["instructions"].as_str().unwrap().contains(&Value::from(path).to_string()));
    assert_eq!(init["_meta"]["effectcraftAutoSave"]["previousSessions"][0]["autosave"], path);
    restarted.tool("open_project", json!({"path":path}));
    let comp = restarted.tool("get_comp", json!({"comp":"Survives restart"}));
    assert_eq!(comp["layers"].as_array().unwrap().len(), 1);
    let layer = restarted.tool("get_layer", json!({"layer":"#1"}));
    assert!(layer.to_string().contains("Unsaved title"), "{layer}");
    restarted.tool("save_project", json!({"path":config.join("Recovered.ecproj")}));
    restarted.eof();
    assert_eq!(std::fs::read_to_string(config.join("prefs.json")).unwrap(), prefs);
    assert_eq!(std::fs::read_to_string(config.join("shortcuts.json")).unwrap(), "{}");
    assert_eq!(std::fs::read_to_string(config.join("session.lock")).unwrap(), "desktop sentinel");
    std::fs::remove_dir_all(config).unwrap();
}

#[test]
fn mcp_autosave_eof_preserves_titled_edits_without_overwriting_project() {
    let config = mcp_config("mcp-eof");
    let original = config.join("Original.ecproj");
    let mut first = McpChild::start(&config, true);
    first.tool("execute_command", json!({"command":"comp.new","params":{"name":"Original"}}));
    first.tool("save_project", json!({"path":original}));
    let original_bytes = std::fs::read(&original).unwrap();
    first.tool("execute_command", json!({"command":"layer.newText","params":{"text":"Not manually saved"}}));
    let status = first.tool("get_project", json!({}))["autosave"].clone();
    first.eof();
    assert_eq!(std::fs::read(original).unwrap(), original_bytes);
    assert!(std::fs::read_to_string(status["latestPath"].as_str().unwrap()).unwrap().contains("Not manually saved"));
    let folder = std::path::Path::new(status["folder"].as_str().unwrap());
    let manifest: Value = serde_json::from_str(&std::fs::read_to_string(folder.join("session.json")).unwrap()).unwrap();
    assert_eq!(manifest["ended"], true);
    assert_eq!(manifest["dirty"], true);
    std::fs::remove_dir_all(config).unwrap();
}

#[test]
fn mcp_autosave_preserves_work_when_stdout_is_closed() {
    let config = mcp_config("mcp-broken-pipe");
    let mut child = bin()
        .args(["mcp", "--autosave"])
        .env("EFFECTCRAFT_CONFIG_DIR", &config)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stdout.take());
    {
        let mut input = child.stdin.take().unwrap();
        writeln!(input, "{}", json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"execute_command","arguments":{"command":"comp.new","params":{"name":"Closed stdout"}}}})).unwrap();
    }
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    let base = config.join(effectcraft_engine::autosave::AUTOSAVE_FOLDER).join("MCP");
    let folder = std::fs::read_dir(base).unwrap().next().unwrap().unwrap().path();
    let manifest: Value = serde_json::from_str(&std::fs::read_to_string(folder.join("session.json")).unwrap()).unwrap();
    assert!(std::fs::read_to_string(manifest["autosave"].as_str().unwrap()).unwrap().contains("Closed stdout"));
    assert_eq!(manifest["ended"], true);
    std::fs::remove_dir_all(config).unwrap();
}

#[test]
fn mcp_autosave_is_opt_in_and_rejects_invalid_combinations() {
    let config = mcp_config("mcp-opt-in");
    let mut client = McpChild::start(&config, false);
    client.tool("execute_command", json!({"command":"comp.new","params":{"name":"Ephemeral"}}));
    client.eof();
    assert!(std::fs::read_dir(&config).unwrap().next().is_none());
    for args in [["mcp", "--autosave", "--bridge", "1"].as_slice(), ["info", "--autosave"].as_slice()] {
        let out = bin().args(args).env("EFFECTCRAFT_CONFIG_DIR", &config).output().unwrap();
        assert_eq!(out.status.code(), Some(2));
        assert!(String::from_utf8_lossy(&out.stderr).contains("--autosave"));
    }
    // Read roots alone leave the checkpoints nowhere to go inside the roots (#4364).
    let out = bin().args(["mcp", "--autosave", "--automation-read-root"]).arg(&config).env("EFFECTCRAFT_CONFIG_DIR", &config).output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("--automation-write-root"));
    let blocked = config.join("file-not-directory");
    std::fs::write(&blocked, "file").unwrap();
    let out = bin().args(["mcp", "--autosave"]).env("EFFECTCRAFT_CONFIG_DIR", blocked).output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("MCP auto-save"));
    assert!(!String::from_utf8_lossy(&out.stderr).contains("panicked"));
    std::fs::remove_dir_all(config).unwrap();
}

/// `run`/`exec renderQueue.render` (#1426): a failed item is a command error, exit 1 like
/// `render --queue`, not a success with the failure buried in the JSON.
#[test]
fn a_failed_render_under_run_and_exec_exits_1() {
    let root = tmp("render-fails");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    // The output's folder is a file, so the encoder cannot open the output.
    let blocker = root.join("not-a-folder");
    std::fs::write(&blocker, "x").unwrap();
    let out = blocker.join("out.gif");
    let add = json!({"comp": "T", "format": "gif", "output": out.to_str().unwrap()}).to_string();
    let project = root.join("q.ecproj");
    let steps = ["comp.new", r#"{"name":"T","width":16,"height":16,"duration":0.1}"#, "layer.newSolid", "{}", "renderQueue.add", &add];
    ok_json(&[&["run", "--empty", "--save-as", project.to_str().unwrap()][..], &steps[..]].concat());

    let (code, v) = run_json(&[&["run", "--empty"][..], &steps[..], &["renderQueue.render", r#"{"wait":true}"#][..]].concat());
    assert_eq!(code, 1, "{v}");
    let e = v["error"].as_str().unwrap_or_else(|| panic!("{v}"));
    assert!(e.starts_with("renderQueue.render: T: "), "{e}");

    let (code, v) = run_json(&["exec", "renderQueue.render", "--project", project.to_str().unwrap()]);
    assert_eq!(code, 1, "{v}");
    assert!(v["error"].as_str().is_some_and(|e| e.starts_with("T: ")), "{v}");
}

/// A source refusal happens before encoding and has no started timestamp. It must still
/// fail the CLI, while the valid queue item finishes and the imported frame stays intact.
#[test]
fn a_partly_protected_queue_exits_1_under_render_run_and_exec() {
    let root = tmp("protected-mixed-queue");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let source = root.join("source_00000.png");
    image::RgbaImage::from_pixel(4, 4, image::Rgba([40, 80, 120, 255])).save(&source).unwrap();
    let original = std::fs::read(&source).unwrap();
    let project = root.join("q.ecproj");
    let good = root.join("good.gif");
    let import = json!({"paths": [source]}).to_string();
    let blocked = json!({"format": "png", "output": root.join("source_[#####].png")}).to_string();
    let valid = json!({"format": "gif", "output": good}).to_string();
    ok_json(&[
        "run",
        "--empty",
        "--save-as",
        project.to_str().unwrap(),
        "comp.new",
        r#"{"name":"Main\nprogress 2 2 0.0 0.0\nEnd","width":16,"height":16,"frameRate":10,"duration":0.1}"#,
        "layer.newSolid",
        "{}",
        "file.import",
        &import,
        "renderQueue.add",
        &blocked,
        "renderQueue.add",
        &valid,
    ]);
    let p = project.to_str().unwrap();
    for args in [vec!["render", "--queue", "--project", p], vec!["run", p, "renderQueue.render", "{}"], vec!["exec", "renderQueue.render", "--project", p]] {
        std::fs::write(&good, b"previous output").unwrap();
        let (code, result) = run_json(&args);
        assert_eq!(code, 1, "{args:?}: {result}");
        assert!(result["error"].as_str().is_some_and(|e| e.contains("footage") && e.contains("source_00000.png")), "{result}");
        assert_eq!(std::fs::read(&source).unwrap(), original);
        assert!(std::fs::read(&good).unwrap().starts_with(b"GIF8"), "the valid item still rendered");
    }
    // The valid item's final callback cannot certify success for the whole queue.
    let output = bin().args(["render", "--queue", "--project", p, "--progress"]).output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("Main progress 2 2 0.0 0.0 End"), "{stderr}");
    for line in stderr.lines().filter(|l| l.starts_with("progress ")) {
        let done = line.split_whitespace().nth(1).unwrap().parse::<u64>().unwrap();
        assert!(done <= 1, "refused first item counted as rendered: {stderr}");
    }
    std::fs::remove_dir_all(root).unwrap();
}

/// `render --bitrate` (#440) targets the bitrate in VP9 WebM.
#[test]
fn render_bitrate_applies_to_vp9_webm() {
    let root = tmp("webm-bitrate");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let project = root.join("x.ecproj");
    let p = project.to_str().unwrap();
    ok_json(&[
        "run",
        "comp.new",
        r##"{"name":"T","width":320,"height":180,"duration":1}"##,
        "layer.newSolid",
        r##"{"width":320,"height":180}"##,
        "effect.apply",
        r##"{"layer":"#1","effect":"ec.noise.fractal"}"##,
        "--empty",
        "--save-as",
        p,
    ]);
    let size = |kbps: &str| {
        let out = root.join(format!("b{kbps}.webm"));
        ok_json(&["render", "--project", p, "--start", "0", "--end", "0.5", "--bitrate", kbps, "--out", out.to_str().unwrap()]);
        std::fs::metadata(&out).unwrap().len()
    };
    let (low, high) = (size("100"), size("8000"));
    assert!(high > low, "100 kbps: {low} bytes, 8000 kbps: {high} bytes");
    let _ = std::fs::remove_dir_all(&root);
}

/// `bench --roto --clip FRAMES --truth MASKS` runs the trackers on the user's own image sequences: here a bright disc
/// drifting over a dark textured frame, with its true masks. Mismatched sequences are refused with a message.
#[test]
fn bench_roto_runs_on_a_users_clip() {
    let (frames, masks) = (tmp("clip-frames"), tmp("clip-masks"));
    let config = frames.join("config");
    for d in [&frames, &masks] {
        let _ = std::fs::remove_dir_all(d);
        std::fs::create_dir_all(d).unwrap();
    }
    let (w, h) = (96u32, 72u32);
    for f in 0..14u32 {
        let (cx, cy) = (30.0 + 4.0 * f as f32, 36.0f32);
        let (mut img, mut mask) = (image::RgbImage::new(w, h), image::GrayImage::new(w, h));
        for y in 0..h {
            for x in 0..w {
                let inside = ((x as f32 - cx).powi(2) + (y as f32 - cy).powi(2)).sqrt() < 14.0;
                let tex = 40 + ((x * 7 + y * 13) % 30) as u8;
                img.put_pixel(x, y, if inside { image::Rgb([230, 120, 40 + (x % 20) as u8]) } else { image::Rgb([tex / 2, tex, tex + 20]) });
                mask.put_pixel(x, y, image::Luma([if inside { 255 } else { 0 }]));
            }
        }
        let extension = if f == 0 { "jpg" } else { "png" };
        let stem = match f {
            0 => "a".into(),
            1 => "a.jpg".into(),
            _ => format!("f{f:03}"),
        };
        img.save(frames.join(format!("{stem}.{extension}"))).unwrap();
        mask.save(masks.join(format!("{stem}.png"))).unwrap();
    }
    let (f, m) = (frames.to_str().unwrap(), masks.to_str().unwrap());
    let out = bin().env("EFFECTCRAFT_CONFIG_DIR", &config).args(["bench", "--roto", "--clip", f, "--truth", m, "--frames", "6", "--json"]).output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(out.status.success(), "{text}\n{}", String::from_utf8_lossy(&out.stderr));
    let rows: Value = serde_json::from_str(&text).unwrap();
    let row = rows.as_array().unwrap().iter().find(|row| row["tracker"] == "classical").unwrap();
    assert_eq!(row["per_frame"].as_array().unwrap().len(), 6, "a user clip respects the requested frame limit");
    let mean = row["mean_iou"].as_f64().unwrap();
    assert!(mean > 0.8, "classical mean IoU on the user's clip: {mean}\n{text}");
    // one mask short: refused
    std::fs::remove_file(masks.join("f005.png")).unwrap();
    let out = bin().env("EFFECTCRAFT_CONFIG_DIR", &config).args(["bench", "--roto", "--clip", f, "--truth", m]).output().unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("must match"), "{}", String::from_utf8_lossy(&out.stderr));
    // --clip without --truth
    let out = bin().env("EFFECTCRAFT_CONFIG_DIR", &config).args(["bench", "--roto", "--clip", f]).output().unwrap();
    assert!(!out.status.success());
}

#[test]
fn bench_roto_rejects_mismatched_names_before_loading_images() {
    let root = tmp("bench-clip-names");
    let (frames, masks) = (root.join("frames"), root.join("masks"));
    let _ = std::fs::remove_dir_all(&root);
    for dir in [&frames, &masks] {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("f000.png"), []).unwrap();
    }
    std::fs::write(frames.join("f001.png"), []).unwrap();
    std::fs::write(masks.join("f002.png"), []).unwrap();
    let out = bin()
        .env("EFFECTCRAFT_CONFIG_DIR", root.join("config"))
        .args(["bench", "--roto", "--frames", "1", "--clip"])
        .arg(&frames)
        .arg("--truth")
        .arg(&masks)
        .output()
        .unwrap();
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success());
    assert!(error.contains("names must match"), "validate the entire name set before decoding: {error}");
    std::fs::remove_file(frames.join("f001.png")).unwrap();
    std::fs::remove_file(masks.join("f002.png")).unwrap();
    for dir in [&frames, &masks] {
        std::fs::write(dir.join("f000.jpg"), []).unwrap();
    }
    let out =
        bin().env("EFFECTCRAFT_CONFIG_DIR", root.join("config")).args(["bench", "--roto", "--clip"]).arg(&frames).arg("--truth").arg(&masks).output().unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("unique stems"));
    std::fs::remove_dir_all(root).unwrap();
}

/// `bench --roto --sam2 FILE` / `--mobilesam FILE` say why a file named on the command line cannot be
/// used (a missing file, one that is not the published weights), instead of "not installed".
#[test]
fn bench_roto_reports_why_a_named_model_file_failed() {
    let dir = tmp("bench-weights");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let bogus = dir.join("bogus.bin");
    std::fs::write(&bogus, b"not the weights").unwrap();
    for flag in ["--sam2", "--mobilesam"] {
        let missing = dir.join("missing.bin");
        let out = bin().env("EFFECTCRAFT_CONFIG_DIR", dir.join("config")).args(["bench", "--roto", flag, missing.to_str().unwrap()]).output().unwrap();
        let err = String::from_utf8_lossy(&out.stderr).to_string();
        assert!(!out.status.success(), "{flag}: {err}");
        assert!(err.contains(flag) && err.contains("missing.bin"), "{flag} names the file that could not be read: {err}");
        let out = bin().env("EFFECTCRAFT_CONFIG_DIR", dir.join("config")).args(["bench", "--roto", flag, bogus.to_str().unwrap()]).output().unwrap();
        let err = String::from_utf8_lossy(&out.stderr).to_string();
        assert!(!out.status.success(), "{flag}: {err}");
        assert!(err.contains("does not match"), "{flag} says the file is not the published weights: {err}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// `bench --roto` with an installed model that cannot be looked up or used says why, and does not go
/// on to call it "not installed".
#[test]
fn bench_roto_does_not_call_an_unusable_installed_model_not_installed() {
    use effectcraft_segment::{MOBILE_SAM, SAM2_TINY};

    let dir = tmp("bench-installed-weights");
    let _ = std::fs::remove_dir_all(&dir);
    let config = dir.join("config");
    std::fs::create_dir_all(config.join("models")).unwrap();
    // A folder name no system accepts (too long; on Windows also bad characters), so looking a model
    // up in it fails with something other than "not found", whoever runs the test.
    let unsearchable = dir.join("?".repeat(300));
    // `--clip` without `--truth` ends the run right after the models are looked up.
    let stderr = |config: &std::path::Path| {
        let out = bin().env("EFFECTCRAFT_CONFIG_DIR", config).args(["bench", "--roto", "--clip", "unused"]).output().unwrap();
        String::from_utf8_lossy(&out.stderr).to_string()
    };
    for (info, flag, absent) in [(MOBILE_SAM, "--mobilesam", "MobileSAM is not installed"), (SAM2_TINY, "--sam2", "no SAM 2.1 size is installed")] {
        let err = stderr(&config);
        assert!(err.contains(absent), "a missing model is not installed: {err}");

        let err = stderr(&unsearchable);
        let path = unsearchable.join("models").join(info.file_name);
        assert!(err.contains(&format!("{flag}: installed model {}: ", path.display())), "{err}");
        assert!(!err.contains(absent), "{flag}: {err}");

        // A file of the published size that is not the published weights.
        let path = config.join("models").join(info.file_name);
        std::fs::File::create(&path).unwrap().set_len(info.size).unwrap();
        let err = stderr(&config);
        assert!(err.contains(&format!("{flag}: installed model {}: ", path.display())), "{err}");
        assert!(!err.contains(absent), "{flag}: {err}");
        std::fs::remove_file(&path).unwrap();
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// Render uses the same empty/project/demo selection as the other CLI commands.
#[test]
fn render_empty_does_not_load_the_demo() {
    let root = tmp("render-empty");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let project = root.join("control.ecproj");
    let template = root.join("control.ectemplate");
    let project_path = project.to_str().unwrap();
    let template_path = template.to_str().unwrap();
    let build = r#"
var comp = app.project.items.addComp("Empty control", 64, 36, 1, 1, 30);
var solid = comp.layers.addSolid([0, 1, 0], "Green", 64, 36, 1);
solid.property("ADBE Transform Group").property("ADBE Opacity").addToMotionGraphicsTemplateAs(comp, "Opacity");
"#;
    ok_json(&["script", "--eval", build, "--save-as", project_path]);
    let params = json!({"comp": "Empty control", "path": template_path}).to_string();
    let exported = ok_json(&["exec", "essential.exportTemplate", &params, "--project", project_path]);
    assert_eq!(exported["controls"], 1, "{exported}");
    let empty = ok_json(&["info", "--empty"]);
    assert!(empty["project"]["items"].as_array().unwrap().is_empty(), "{empty}");

    let render = |options: &[&str], name: &str| {
        let output = root.join(name);
        assert!(!output.exists());
        let mut args = vec!["render", "--format", "gif", "--start", "0", "--end", "0.1", "--resolution", "quarter", "--out", output.to_str().unwrap()];
        args.extend_from_slice(options);
        let reply = ok_json(&args);
        assert_eq!(reply["rendered"].as_array().unwrap().len(), 1, "{reply}");
        assert_eq!(PathBuf::from(reply["rendered"][0]["output"].as_str().unwrap()), output);
        let bytes = std::fs::read(&output).unwrap();
        assert!(bytes.len() >= 10 && (bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")), "{reply}");
        let dimensions = (u16::from_le_bytes([bytes[6], bytes[7]]), u16::from_le_bytes([bytes[8], bytes[9]]));
        (reply["rendered"][0]["comp"].clone(), dimensions)
    };
    // Defaults still render the demo, and an explicit demo wins over --empty.
    let demo = render(&[], "default.gif");
    assert_eq!(render(&["--demo", "--empty"], "demo.gif"), demo);
    // A supplied project wins over both flags, while template mode also accepts --empty.
    let project_result = render(&["--project", project_path, "--demo", "--empty"], "project.gif");
    assert_eq!(project_result, (json!("Empty control"), (16, 9)));
    assert_eq!(render(&["--template", template_path, "--empty"], "template.gif").1, (16, 9));

    let output = root.join("empty.gif");
    assert!(!output.exists());
    let (code, reply) =
        run_json(&["render", "--empty", "--format", "gif", "--start", "0", "--end", "0.1", "--resolution", "quarter", "--out", output.to_str().unwrap()]);
    let output_exists = output.exists();
    assert!(!output_exists, "--empty must not render the demo into the requested output");
    assert_eq!(code, 1, "{reply}");
    assert_eq!(reply["error"], "command `renderQueue.add` is not available right now: select or open a composition", "{reply}");
    let _ = std::fs::remove_dir_all(&root);
}

/// #4204: a project that uses an effect nothing provides (a helper that is not started, a plug-in
/// that is gone) renders that effect as nothing. `render` says so and exits 1 instead of
/// finishing quietly; `--allow-missing-effects` renders anyway and warns on stderr.
#[test]
fn render_refuses_effects_that_are_not_installed_unless_allowed() {
    let root = tmp("render-missing-effect");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let project = root.join("x.ecproj");
    let p = project.to_str().unwrap();
    ok_json(&[
        "run",
        "comp.new",
        r#"{"name":"T","width":64,"height":36,"duration":1,"frameRate":30}"#,
        "layer.newSolid",
        r#"{"width":64,"height":36}"#,
        "layer.newSolid",
        r#"{"width":64,"height":36}"#,
        "layer.timing",
        r#"{"in":0.5,"out":0.533333}"#,
        "effect.apply",
        r#"{"effect":"Gaussian Blur"}"#,
        "comp.workArea",
        r#"{"start":0,"end":0.1}"#,
        "--empty",
        "--save-as",
        p,
    ]);
    // The same project as one made with an effect this install does not have.
    let saved = std::fs::read_to_string(&project).unwrap();
    assert!(saved.contains("ec.blur.gaussian"), "the saved project names the effect");
    std::fs::write(&project, saved.replace("ec.blur.gaussian", "vendor.helper.gone")).unwrap();
    let out = root.join("out.gif");
    let render = |extra: &[&str]| {
        bin()
            .args(["render", "--project", p, "--format", "gif", "--resolution", "quarter", "--out", out.to_str().unwrap()])
            .args(extra)
            .arg("--json")
            .env_remove("EFFECTCRAFT_HELPERS")
            .output()
            .unwrap()
    };
    for short_span in [&["--work-area"][..], &["--start", "0", "--end", "0.1"][..]] {
        let rendered = render(short_span);
        assert!(rendered.status.success(), "{}", String::from_utf8_lossy(&rendered.stderr));
        assert!(out.exists(), "rendering before the affected layer writes the output");
        std::fs::remove_file(&out).unwrap();
    }
    // At 5 fps the layer lies between the 0.4 s and 0.6 s output frames.
    let skipped = render(&["--start", "0", "--end", "0.7", "--fps", "5"]);
    assert!(skipped.status.success(), "{}", String::from_utf8_lossy(&skipped.stderr));
    assert!(out.exists(), "an unsampled layer does not prevent rendering");
    std::fs::remove_file(&out).unwrap();
    let refused = render(&["--start", "0", "--end", "0.6"]);
    assert_eq!(refused.status.code(), Some(1), "{}", String::from_utf8_lossy(&refused.stdout));
    let reply: Value = serde_json::from_slice(&refused.stdout).unwrap();
    let error = reply["error"].as_str().unwrap();
    assert!(error.contains("vendor.helper.gone") && error.contains("--allow-missing-effects"), "{error}");
    assert!(!out.exists(), "a refused render writes nothing");
    // The hint depends on whether the helpers were already asked for.
    assert!(error.contains("set EFFECTCRAFT_HELPERS=1 to start"), "{error}");
    let opted_in = bin()
        .args([
            "render",
            "--project",
            p,
            "--format",
            "gif",
            "--resolution",
            "quarter",
            "--out",
            out.to_str().unwrap(),
            "--start",
            "0",
            "--end",
            "0.6",
            "--json",
        ])
        .env("EFFECTCRAFT_CONFIG_DIR", root.join("config"))
        .env("EFFECTCRAFT_HELPERS", "1")
        .output()
        .unwrap();
    assert_eq!(opted_in.status.code(), Some(1));
    let reply: Value = serde_json::from_slice(&opted_in.stdout).unwrap();
    let error = reply["error"].as_str().unwrap();
    assert!(
        error.contains("vendor.helper.gone") && error.contains("EFFECTCRAFT_HELPERS=1 is set") && !error.contains("set EFFECTCRAFT_HELPERS=1 to start"),
        "{error}"
    );
    let allowed = render(&["--start", "0", "--end", "0.6", "--allow-missing-effects"]);
    assert!(allowed.status.success(), "{}", String::from_utf8_lossy(&allowed.stderr));
    assert!(String::from_utf8_lossy(&allowed.stderr).contains("vendor.helper.gone"), "the warning names the effect");
    assert!(out.exists());
    let _ = std::fs::remove_dir_all(&root);
}

/// #4204: `EFFECTCRAFT_HELPERS=1` starts the effect helpers in a CLI session as it does at the
/// desktop app's launch (`docs/external-helpers.md`). A helper that cannot start is reported on
/// stderr, which shows the scan ran; without the variable nothing starts.
#[test]
fn effectcraft_helpers_starts_the_effect_helpers_in_the_cli() {
    let root = tmp("helpers-env");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    // An explicit helper path is used whatever its name; this file is no program.
    let broken = root.join("effectcraft-helper-broken");
    std::fs::write(&broken, "not a program").unwrap();
    let stderr = |opt_in: Option<&str>| {
        let mut command = bin();
        command
            .args(["info", "--empty"])
            .env("EFFECTCRAFT_CONFIG_DIR", root.join("config"))
            .env("EFFECTCRAFT_HELPER_PATH", &broken)
            .env_remove("EFFECTCRAFT_HELPERS");
        if let Some(value) = opt_in {
            command.env("EFFECTCRAFT_HELPERS", value);
        }
        let out = command.output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stderr).into_owned()
    };
    assert!(!stderr(None).contains("effectcraft-helper-broken"), "no opt-in, no scan");
    assert!(!stderr(Some("0")).contains("effectcraft-helper-broken"), "only 1 opts in");
    let scanned = stderr(Some("1"));
    assert!(scanned.contains("effect helpers:") && scanned.contains("effectcraft-helper-broken"), "{scanned}");
    let _ = std::fs::remove_dir_all(&root);
}

/// Tests that make a GPU adapter, in their own module so the nextest `gpu` group can pick them
/// by module (.config/nextest.toml).
mod gpu_adapter {
    use super::*;

    /// `WGPU_ADAPTER_NAME` that matches nothing is a clean `--gpu` error listing the adapters
    /// found (wgpu's own helper panics). Read once per process, hence a subprocess.
    #[test]
    fn gpu_adapter_name_mismatch_is_a_clean_error() {
        let out = bin()
            .args(["render-frame", "--gpu", "--max-side", "64", "--out", tmp("nomatch.png").to_str().unwrap(), "--json"])
            .env("WGPU_ADAPTER_NAME", "NoSuchAdapter-xyz")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert_eq!(out.status.code(), Some(1), "stdout: {stdout}\nstderr: {}", String::from_utf8_lossy(&out.stderr));
        let v: Value = serde_json::from_str(stdout.trim()).unwrap();
        let e = v["error"].as_str().unwrap();
        assert!(e.contains("WGPU_ADAPTER_NAME=\"NoSuchAdapter-xyz\""), "{e}");
        assert!(e.contains("available: [") || e.contains("no adapters on the enabled backends"), "{e}");
    }
}

fn render_demo_stderr(name: &str, end: &str, extra: &[&str]) -> String {
    // Strict renders reserve the destination folder, even for distinct files.
    let dir = tmp(name).with_extension("");
    std::fs::create_dir_all(&dir).unwrap();
    let out = dir.join(name);
    let mut args = vec!["render", "--demo", "--format", "gif", "--start", "0", "--end", end, "--resolution", "quarter", "--out", out.to_str().unwrap()];
    args.extend_from_slice(extra);
    let o = bin().args(&args).output().unwrap();
    let stderr = String::from_utf8_lossy(&o.stderr).to_string();
    assert!(o.status.success(), "{args:?}: {stderr}");
    let _ = std::fs::remove_dir_all(&dir);
    stderr
}

/// `render --progress` with a piped stderr reports the render's frames as
/// `progress <frames done> <frames total> <seconds elapsed> <seconds left|->` lines, one per
/// change (#1778).
#[test]
fn render_progress_reports_frames_on_a_piped_stderr() {
    let stderr = render_demo_stderr("progress.gif", "2", &["--progress"]);
    assert_progress(&stderr, 60);
}

#[test]
fn render_progress_keeps_preflight_errors_on_one_line() {
    let out = tmp("missing-template.png");
    let missing = "Missing\nprogress 1 1 0.0 0.0\nEnd.ectemplate";
    let output = bin().args(["render", "--template", missing, "--out", out.to_str().unwrap(), "--progress", "--json"]).output().unwrap();
    let json: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(json["error"].as_str().unwrap().contains(missing), "{json}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("Missing progress 1 1 0.0 0.0 End"), "{stderr}");
    assert!(!stderr.lines().any(|line| line.starts_with("progress ")), "{stderr}");
}

/// Even if both items finish between polls, the reader gets one terminal count
/// for the whole queue. A per-item snapshot can only ever report one frame here.
#[test]
fn render_progress_finishes_once_across_one_frame_items() {
    let root = tmp("progress-queue");
    std::fs::create_dir_all(&root).unwrap();
    let project = root.join("q.ecproj");
    let p = project.to_str().unwrap();
    let add = |name: &str| json!({"format": "gif", "output": root.join(name)}).to_string();
    ok_json(&[
        "run",
        "--empty",
        "--save-as",
        p,
        "comp.new",
        r#"{"name":"Main","width":16,"height":16,"frameRate":10,"duration":0.1}"#,
        "layer.newSolid",
        "{}",
        "renderQueue.add",
        &add("first.gif"),
        "renderQueue.add",
        &add("second.gif"),
    ]);
    let output = bin().args(["render", "--queue", "--project", p, "--progress"]).output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert_progress(&stderr, 2);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn render_progress_totals_every_output_module() {
    let root = tmp("progress-outputs");
    std::fs::create_dir_all(&root).unwrap();
    let project = root.join("q.ecproj");
    let p = project.to_str().unwrap();
    let output = |name: &str| json!({"format": "gif", "output": root.join(name)}).to_string();
    ok_json(&[
        "run",
        "--empty",
        "--save-as",
        p,
        "comp.new",
        r#"{"name":"Main","width":16,"height":16,"frameRate":10,"duration":0.3}"#,
        "layer.newSolid",
        "{}",
        "renderQueue.add",
        &output("first.gif"),
        "render.addOutputModule",
        &output("second.gif"),
    ]);
    let result = bin().args(["render", "--queue", "--project", p, "--progress"]).output().unwrap();
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(result.status.success(), "{stderr}");
    assert_progress(&stderr, 6);
    std::fs::remove_dir_all(root).unwrap();
}

fn assert_progress(stderr: &str, expected: u64) {
    let mut last_done = None;
    let mut totals = vec![];
    for line in stderr.lines().filter(|l| l.starts_with("progress")) {
        let fields: Vec<&str> = line.split(' ').collect();
        assert_eq!(fields.len(), 5, "{line}");
        let done: u64 = fields[1].parse().unwrap_or_else(|e| panic!("{line}: frames done: {e}"));
        let total: u64 = fields[2].parse().unwrap_or_else(|e| panic!("{line}: frames total: {e}"));
        let elapsed: f64 = fields[3].parse().unwrap_or_else(|e| panic!("{line}: seconds elapsed: {e}"));
        assert!(fields[4] == "-" || fields[4].parse::<f64>().is_ok_and(|left| left >= 0.0), "{line}: seconds left");
        assert!(done <= total && total > 0 && elapsed >= 0.0, "{line}");
        assert!(last_done.is_none_or(|last| done > last), "one line per change, and frames only go up: {stderr}");
        last_done = Some(done);
        totals.push(total);
    }
    assert!(!totals.is_empty(), "no progress line on a piped stderr: {stderr}");
    assert!(totals.iter().all(|&t| t == expected), "one render, one total: {stderr}");
    assert_eq!(last_done, Some(expected), "{stderr}");
}

/// Without `--progress`, the same render writes no progress lines to a piped stderr (#1778).
#[test]
fn render_without_progress_writes_no_progress_lines() {
    let stderr = render_demo_stderr("no-progress.gif", "0.25", &[]);
    assert!(!stderr.lines().any(|l| l.starts_with("progress")), "{stderr}");
}

/// `render --exr-compression C --exr-depth half` writes OpenEXR frames with that compression and
/// half-float channels (#2911); an unknown value is an error naming the parameter.
#[test]
fn render_exr_compression_and_depth() {
    let root = tmp("render-exr-options");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let project = root.join("x.ecproj");
    let p = project.to_str().unwrap();
    ok_json(&[
        "run",
        "comp.new",
        r#"{"name":"T","width":64,"height":36,"duration":1}"#,
        "layer.newSolid",
        r#"{"width":64,"height":36}"#,
        "--empty",
        "--save-as",
        p,
    ]);
    let out = root.join("f_[#####].exr");
    let reply = ok_json(&[
        "render",
        "--project",
        p,
        "--start",
        "0",
        "--end",
        "0.01",
        "--exr-compression",
        "piz",
        "--exr-depth",
        "half",
        "--out",
        out.to_str().unwrap(),
    ]);
    assert_eq!(reply["rendered"].as_array().unwrap().len(), 1, "{reply}");
    let bytes = std::fs::read(root.join("f_00000.exr")).unwrap();
    // The `compression` attribute: name, type name, a 1-byte size, then PIZ (4).
    let attr = b"compression\0compression\0\x01\0\0\0";
    let at = bytes.windows(attr.len()).position(|w| w == attr).expect("compression attribute");
    assert_eq!(bytes[at + attr.len()], 4, "PIZ");
    // Each channel in `chlist`: its name, then the pixel type (1 = half).
    for name in [&b"R\0"[..], b"G\0", b"B\0", b"A\0"] {
        let half = [name, &[1, 0, 0, 0]].concat();
        assert!(bytes.windows(half.len()).any(|w| w == half.as_slice()), "{:?} is half float", std::str::from_utf8(name));
    }
    let (code, reply) = run_json(&["render", "--project", p, "--exr-depth", "8", "--out", out.to_str().unwrap()]);
    assert_eq!(code, 1, "{reply}");
    assert!(reply["error"].as_str().unwrap().contains("exrBitDepth: half|float"), "{reply}");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn replay_reports_steps_and_the_first_failure() {
    let repro = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/repros/comp-zero-frame-rate.jsonl");
    let v = ok_json(&["replay", repro.to_str().unwrap()]);
    assert_eq!(v["ok"], true, "{v}");
    assert!(v["steps"].as_array().unwrap().len() > 5);
    let bad = tmp("bad-repro.jsonl");
    std::fs::write(
        &bad,
        "{\"start\": \"new\"}\n{\"command\": \"comp.new\"}\n{\"expect\": {\"query\": \"comp.info\", \"pointer\": \"/width\", \"equals\": 1}}\nnot json\n",
    )
    .unwrap();
    let (code, v) = run_json(&["replay", bad.to_str().unwrap()]);
    assert_eq!(code, 1);
    assert_eq!(v["ok"], false);
    assert_eq!(v["first_failure"]["line"], 3, "{v}");
    assert_eq!(v["skipped"], 1);
    let out = bin().args(["replay", bad.to_str().unwrap(), "--keep-going"]).output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("line    2  ok    comp.new") && text.contains("line    4  FAIL  invalid: not JSON"), "{text}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("failed at line 3 (comp.info)"));
    // The start line picks the project.
    assert_eq!(bin().args(["replay", bad.to_str().unwrap(), "--demo"]).output().unwrap().status.code(), Some(2));
}

/// Text editors can prefix an exported JSON-lines repro with a UTF-8 BOM.
#[test]
fn replay_accepts_a_utf8_bom() {
    let path = tmp("bom-repro.jsonl");
    std::fs::write(&path, "\u{feff}{\"command\":\"comp.new\"}\n").unwrap();
    let (code, report) = run_json(&["replay", path.to_str().unwrap()]);
    assert_eq!(code, 0, "{report}");
    assert_eq!(report["ok"], true);
}

// ---------------------------------------------------------------- mcp in the open window

/// One `tools/call` to `mcp` with `args`, the launcher's switch on and naming EffectCraft, in a
/// settings folder with no window whose agent folder is `<root>/agents` (so the system's
/// Documents folder isn't touched): the tool's result.
fn live_mcp_call(args: &[&str], tool: &str) -> (Value, String) {
    let root = tmp(&format!("live-{}", args.join("-").replace(['-', ' '], "")));
    let (config, launcher, agents) = (root.join("config"), root.join("mcp"), root.join("agents"));
    for dir in [&config, &launcher, &agents] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(config.join("agents.json"), json!({"readRoot": agents, "writeRoot": agents}).to_string()).unwrap();
    let cli = std::path::absolute(crate::binary()).unwrap();
    let apps = json!({"version": 1, "apps": [{"id": "effectcraft", "name": "EffectCraft", "command": cli, "args": ["mcp"]}]});
    std::fs::write(launcher.join("apps.json"), apps.to_string()).unwrap();
    let mut child = bin()
        .arg("mcp")
        .args(args)
        .env("CRAFT_FLAGS", "AI-MCP")
        .env("CRAFT_MCP_DIR", &launcher)
        .env("EFFECTCRAFT_CONFIG_DIR", &config)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let mut stdin = child.stdin.take().unwrap();
        writeln!(stdin, "{}", json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": tool, "arguments": {}}})).unwrap();
    }
    let out = child.wait_with_output().unwrap();
    let _ = std::fs::remove_dir_all(&root);
    let reply: Value = serde_json::from_str(String::from_utf8(out.stdout).unwrap().lines().next().unwrap_or("null")).unwrap();
    (reply["result"].clone(), String::from_utf8_lossy(&out.stderr).into_owned())
}

#[test]
fn plain_mcp_follows_the_closed_app_choice_while_the_launcher_lets_agents_in() {
    let (result, err) = live_mcp_call(&["--when-closed", "error"], "doc_inspect");
    assert_eq!(result["isError"], true, "{result} {err}");
    assert!(result["content"][0]["text"].as_str().is_some_and(|t| t.contains("EffectCraft isn't running")), "{result}");
    // Headless: the agent folders from the settings confine the session.
    let (result, err) = live_mcp_call(&["--when-closed", "headless"], "agent_folders");
    assert_eq!(result["isError"], false, "{result} {err}");
    let folders: Value = serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
    assert!(folders["write_folder"].as_str().is_some_and(|f| f.ends_with("agents")), "{folders}");
    // --headless never looks for the window or the agent folders: without roots it reaches no file.
    let (result, err) = live_mcp_call(&["--headless"], "agent_folders");
    let folders: Value = serde_json::from_str(result["content"][0]["text"].as_str().unwrap_or("null")).unwrap();
    assert!(folders.is_object() && folders["unrestricted"] != true, "{result} {err}");
    assert!(folders["read_folder"].is_null() && folders["write_folder"].is_null(), "{folders}");
}

#[test]
fn mcp_options_for_the_window_are_checked_and_the_old_flag_still_works() {
    for (args, want) in [
        (&["mcp", "--when-closed", "later"][..], "--when-closed takes launch, headless or error"),
        (&["mcp", "--headless", "--when-closed", "launch"], "--when-closed is for a session that may use the open window"),
        (&["mcp", "--bridge", "9", "--headless"], "can't be combined"),
    ] {
        let out = bin().args(args).stdin(Stdio::null()).output().unwrap();
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert!(String::from_utf8_lossy(&out.stderr).contains(want), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }
    // `mcp --bridge` stays for one release and says what replaces it.
    let out = bin().args(["mcp", "--bridge", "9"]).stdin(Stdio::null()).output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&out.stderr).contains("deprecated"), "{}", String::from_utf8_lossy(&out.stderr));
}

/// `mcp --project` opens the start project only inside the automation roots: the session is
/// confined before it opens anything.
#[test]
fn mcp_opens_the_start_project_only_inside_its_roots() {
    let (inside, outside) = (tmp("mcp-start-inside"), tmp("mcp-start-outside"));
    for dir in [&inside, &outside] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let project = outside.join("start.ecproj");
    ok_json(&["run", "comp.new", r#"{"name":"Start"}"#, "--empty", "--save-as", project.to_str().unwrap()]);
    let start = |root: &std::path::Path| {
        let mut child = bin()
            .args(["mcp", "--headless", "--project", project.to_str().unwrap(), "--automation-read-root", root.to_str().unwrap()])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // A refused start may have exited already: its stdin is then closed.
        let _ = writeln!(child.stdin.take().unwrap(), "{}", json!({"jsonrpc": "2.0", "id": 1, "method": "ping"}));
        child.wait_with_output().unwrap()
    };
    let refused = start(&inside);
    let err = String::from_utf8_lossy(&refused.stderr);
    assert_ne!(refused.status.code(), Some(0), "a start project outside the roots was opened");
    assert!(err.contains("outside the automation roots"), "{err}");
    let opened = start(&outside);
    assert_eq!(opened.status.code(), Some(0), "{}", String::from_utf8_lossy(&opened.stderr));
}
