//! MCP protocol round-trips, in-process (headless) and against a fake control channel (bridge).

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;

use serde_json::{Value, json};

use crate::{Backend, McpServer, Session, base64, png_size};

fn server() -> McpServer {
    McpServer::new(Backend::headless(Session::default()))
}

/// Send a request, return its `result` (panics on a JSON-RPC error).
fn rpc(s: &mut McpServer, id: u64, method: &str, params: Value) -> Value {
    let line = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}).to_string();
    let reply: Value = serde_json::from_str(&s.handle_line(&line).expect("reply")).unwrap();
    assert_eq!(reply["jsonrpc"], "2.0");
    assert_eq!(reply["id"], id);
    assert!(reply.get("error").is_none(), "{method}: {reply}");
    reply["result"].clone()
}

/// Call a tool; returns (content, isError).
fn call(s: &mut McpServer, name: &str, args: Value) -> (Vec<Value>, bool) {
    let r = rpc(s, 99, "tools/call", json!({"name": name, "arguments": args}));
    (r["content"].as_array().unwrap().clone(), r["isError"].as_bool().unwrap())
}

/// Call a tool that returns JSON text; panics if it failed.
fn call_json(s: &mut McpServer, name: &str, args: Value) -> Value {
    let (c, err) = call(s, name, args.clone());
    assert!(!err, "{name} {args}: {c:?}");
    assert_eq!(c[0]["type"], "text");
    serde_json::from_str(c[0]["text"].as_str().unwrap()).unwrap()
}

#[test]
fn property_group_error_points_to_layer_inspection() {
    let mut s = server();
    call_json(&mut s, "execute_command", json!({"command": "comp.new", "params": {"name": "Main"}}));
    let l = call_json(&mut s, "execute_command", json!({"command": "layer.newText", "params": {"text": "Hi"}}))["layer"].clone();
    call_json(&mut s, "execute_command", json!({"command": "comp.renderer", "params": {"renderer": "advanced3d"}}));
    for tool in ["get_property", "set_property", "add_keyframe"] {
        let mut args = json!({"layer": l, "path": "geometryOptions", "time": 0});
        if tool != "get_property" {
            args["value"] = json!(0);
        }
        let (content, err) = call(&mut s, tool, args);
        assert!(err, "{tool}: {content:?}");
        let text = content[0]["text"].as_str().unwrap();
        assert!(text.contains("is a property group"), "{tool}: {text}");
        assert!(text.contains("get_layer"), "{tool}: {text}");
    }
    let tree = call_json(&mut s, "get_layer", json!({"layer": l, "flat": true}));
    assert!(tree["properties"].as_array().unwrap().iter().any(|p| p["path"] == "geometryOptions/extrusionDepth"));
    assert!(call_json(&mut s, "get_property", json!({"layer": l, "path": "geometryOptions/extrusionDepth"}))["value"].is_number());
}

/// Enum properties list their values and labels, so a client can set one without guessing (#2085).
#[test]
fn enum_properties_list_their_options() {
    let mut s = server();
    call_json(&mut s, "execute_command", json!({"command": "comp.new", "params": {"name": "probe"}}));
    call_json(&mut s, "execute_command", json!({"command": "layer.newText", "params": {"name": "T", "text": "Hello"}}));
    call_json(&mut s, "execute_command", json!({"command": "layer.addTextAnimator", "params": {"layer": "T", "properties": ["opacity"], "name": "A"}}));
    let path = "text/animators/animator/selectors/rangeSelector/advanced/shape";
    let shapes = ["Square", "Ramp Up", "Ramp Down", "Triangle", "Round", "Smooth"];
    let expected = json!(shapes.iter().enumerate().map(|(value, label)| json!({"value": value, "label": label})).collect::<Vec<_>>());

    let p = call_json(&mut s, "get_property", json!({"layer": "T", "path": path}));
    assert_eq!(p["type"], "enum");
    assert_eq!(p["options"], expected, "{p}");
    let opacity = call_json(&mut s, "get_property", json!({"layer": "T", "path": "transform/opacity"}));
    assert!(opacity.get("options").is_none(), "{opacity}");

    fn find<'a>(node: &'a Value, path: &str) -> Option<&'a Value> {
        if node["path"] == path {
            return Some(node);
        }
        node["children"].as_array()?.iter().find_map(|c| find(c, path))
    }
    let tree = call_json(&mut s, "get_layer", json!({"layer": "T"}));
    let node = find(&tree["properties"], path).unwrap_or_else(|| panic!("{tree}"));
    assert_eq!(node["options"], expected);
    assert!(find(&tree["properties"], "transform/opacity").unwrap()["options"].is_null());

    let flat = call_json(&mut s, "get_layer", json!({"layer": "T", "flat": true}));
    let props = flat["properties"].as_array().unwrap();
    assert_eq!(props.iter().find(|p| p["path"] == path).unwrap()["options"], expected);
    assert!(props.iter().find(|p| p["path"] == "transform/opacity").unwrap().get("options").is_none());

    // Path Options ▸ Path offers None and the layer's masks, as the Timeline does.
    for _ in 0..2 {
        call_json(&mut s, "execute_command", json!({"command": "mask.new", "params": {"layer": "T", "vertices": [[0, 0], [40, 0], [40, 40]], "closed": true}}));
    }
    let masks = json!([{"value": 0, "label": "None"}, {"value": 1, "label": "Mask 1"}, {"value": 2, "label": "Mask 2"}]);
    let p = call_json(&mut s, "get_property", json!({"layer": "T", "path": "text/pathOptions/path"}));
    assert_eq!(p["options"], masks, "{p}");
    let tree = call_json(&mut s, "get_layer", json!({"layer": "T"}));
    assert_eq!(find(&tree["properties"], "text/pathOptions/path").unwrap_or_else(|| panic!("{tree}"))["options"], masks);
}

#[test]
fn initialize_and_list_tools() {
    let mut s = server();
    let r = rpc(&mut s, 1, "initialize", json!({"protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": {"name": "t", "version": "0"}}));
    assert_eq!(r["protocolVersion"], "2025-03-26");
    assert_eq!(r["serverInfo"]["name"], "effectcraft");
    assert!(r["capabilities"]["tools"].is_object());
    // Unknown revision: we answer with our latest.
    let r = rpc(&mut s, 2, "initialize", json!({"protocolVersion": "1999-01-01"}));
    assert_eq!(r["protocolVersion"], crate::server::PROTOCOL_VERSIONS[0]);
    // Notifications get no reply.
    assert!(s.handle_line(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#).is_none());
    assert_eq!(rpc(&mut s, 3, "ping", json!({})), json!({}));

    let tools = rpc(&mut s, 4, "tools/list", json!({}))["tools"].as_array().unwrap().clone();
    let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    for want in [
        "list_commands",
        "execute_command",
        "run_script",
        "get_project",
        "get_comp",
        "get_layer",
        "get_property",
        "set_property",
        "add_keyframe",
        "render_frame",
        "open_project",
        "save_project",
        "undo",
        "redo",
    ] {
        assert!(names.contains(&want), "missing {want}");
    }
    assert!(!names.contains(&"screenshot"), "bridge-only tools are hidden headless");
    for t in &tools {
        assert!(t["description"].as_str().unwrap().len() > 20);
        assert_eq!(t["inputSchema"]["type"], "object");
    }
}

#[test]
fn protocol_errors() {
    let mut s = server();
    let r: Value = serde_json::from_str(&s.handle_line("{not json").unwrap()).unwrap();
    assert_eq!(r["error"]["code"], -32700);
    let r: Value = serde_json::from_str(&s.handle_line(r#"{"jsonrpc":"2.0","id":5,"method":"nope"}"#).unwrap()).unwrap();
    assert_eq!(r["error"]["code"], -32601);
    let r: Value = serde_json::from_str(&s.handle_line(r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"screenshot"}}"#).unwrap()).unwrap();
    assert_eq!(r["error"]["code"], -32602);
    // Batches.
    let r: Value =
        serde_json::from_str(&s.handle_line(r#"[{"jsonrpc":"2.0","id":7,"method":"ping"},{"jsonrpc":"2.0","method":"notifications/x"}]"#).unwrap()).unwrap();
    assert_eq!(r.as_array().unwrap().len(), 1);
    // Tool failures are in-band.
    let (c, err) = call(&mut s, "execute_command", json!({"command": "no.such"}));
    assert!(err);
    assert!(c[0]["text"].as_str().unwrap().contains("unknown command"));
    let (_, err) = call(&mut s, "render_frame", json!({}));
    assert!(err, "no comp yet");
    // Unknown params are rejected with the accepted keys, not silently ignored.
    let (c, err) = call(&mut s, "execute_command", json!({"command": "comp.new", "params": {"nmae": "X"}}));
    assert!(err);
    assert!(c[0]["text"].as_str().unwrap().contains("accepted: name, width"), "{c:?}");
}

#[test]
fn headless_workflow() {
    let mut s = server();
    rpc(&mut s, 1, "initialize", json!({"protocolVersion": "2025-06-18"}));

    let cmds = call_json(&mut s, "list_commands", json!({"filter": "layer.new"}));
    assert!(cmds.as_array().unwrap().iter().any(|c| c["id"] == "layer.newSolid"));

    call_json(&mut s, "execute_command", json!({"command": "comp.new", "params": {"name": "Main", "width": 320, "height": 180, "duration": 4}}));
    let l =
        call_json(&mut s, "execute_command", json!({"command": "layer.newSolid", "params": "{\"color\":\"#ff0000\",\"width\":100,\"height\":100}"}))["layer"]
            .clone();
    assert!(l.is_u64());

    let comp = call_json(&mut s, "get_comp", json!({"comp": "Main"}));
    assert_eq!(comp["width"], 320);
    assert_eq!(comp["layers"][0]["id"], l);

    let p = call_json(&mut s, "set_property", json!({"layer": l, "path": "transform/opacity", "value": 50}));
    assert_eq!(p["value"], 50.0);
    assert_eq!(call_json(&mut s, "get_property", json!({"layer": "#1", "path": "transform/opacity"}))["value"], 50.0);

    let p = call_json(
        &mut s,
        "add_keyframe",
        json!({"layer": l, "path": "transform/position", "keys": [{"time": 0, "value": [0, 90]}, {"time": 2, "value": [320, 90]}], "interpolation": "easyEase"}),
    );
    assert_eq!(p["keys"].as_array().unwrap().len(), 2);
    assert_eq!(p["keys"][0]["out"], "Bezier");
    let mid = call_json(&mut s, "get_property", json!({"layer": l, "path": "transform/position", "time": 1.0}));
    assert!((mid["value"][0].as_f64().unwrap() - 160.0).abs() < 1.0, "{mid}");

    call_json(&mut s, "execute_command", json!({"command": "layer.timing", "params": {"layer": l, "start": 1.0}}));
    let p = call_json(
        &mut s,
        "add_keyframe",
        json!({"layer": l, "path": "transform/scale", "keys": [{"time": 1.5, "value": [50, 50]}, {"time": 2.5, "value": [100, 100]}], "timeBase": "comp", "interpolation": "hold"}),
    );
    let times: Vec<f64> = p["keys"].as_array().unwrap().iter().map(|k| k["time"].as_f64().unwrap()).collect();
    assert!((times[0] - 0.5).abs() < 0.02 && (times[1] - 1.5).abs() < 0.02, "layer-time keys: {times:?}");
    assert_eq!(p["keys"][0]["out"], "Hold", "the comp-time keys were selected for the interpolation");
    call_json(&mut s, "set_property", json!({"layer": l, "path": "transform/scale", "value": [75, 75], "time": 3.0, "timeBase": "comp"}));
    let p = call_json(&mut s, "get_property", json!({"layer": l, "path": "transform/scale"}));
    assert!(p["keys"].as_array().unwrap().iter().any(|k| (k["time"].as_f64().unwrap() - 2.0).abs() < 0.02), "{p}");

    let p = call_json(&mut s, "set_property", json!({"layer": l, "path": "transform/rotation", "expression": "time * 90"}));
    assert_eq!(p["expression"], "time * 90");

    let tree = call_json(&mut s, "get_layer", json!({"layer": l, "flat": true}));
    let props = tree["properties"].as_array().unwrap();
    assert!(props.iter().any(|p| p["path"] == "transform/position" && p["keys"] == 2));

    let (c, err) = call(&mut s, "render_frame", json!({"time": 1.0, "max_side": 160}));
    assert!(!err, "{c:?}");
    assert_eq!(c[0]["type"], "image");
    assert_eq!(c[0]["mimeType"], "image/png");
    let png = base64::decode(c[0]["data"].as_str().unwrap()).unwrap();
    assert_eq!(png_size(&png), Some((160, 90)));
    let info: Value = serde_json::from_str(c[1]["text"].as_str().unwrap()).unwrap();
    assert_eq!(info["width"], 160);

    let before = call_json(&mut s, "get_project", json!({}))["undo"].as_array().unwrap().len();
    let u = call_json(&mut s, "undo", json!({"steps": 2}));
    assert_eq!(u["steps"], 2);
    assert_eq!(u["undoStack"].as_array().unwrap().len(), before - 2);
    call_json(&mut s, "redo", json!({"steps": 2}));
    assert_eq!(call_json(&mut s, "get_project", json!({}))["undo"].as_array().unwrap().len(), before);

    let dir = std::env::temp_dir().join(format!("ec-mcp-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("t.ecproj").to_string_lossy().into_owned();
    let saved = call_json(&mut s, "save_project", json!({"path": path}));
    assert_eq!(saved["dirty"], false);
    call_json(&mut s, "open_project", json!({"new": true}));
    assert!(call(&mut s, "get_comp", json!({})).1, "empty project has no comp");
    let proj = call_json(&mut s, "open_project", json!({"path": path}));
    assert_eq!(proj["items"].as_array().unwrap().len(), 3, "comp + Solids folder + solid: {proj}");
    let p = call_json(&mut s, "get_property", json!({"comp": "Main", "layer": "#1", "path": "transform/position"}));
    assert_eq!(p["keys"].as_array().unwrap().len(), 2);
    let _ = std::fs::remove_dir_all(dir);
}

/// An expression with a syntax error is kept but disabled; set_property and get_property report
/// its error, and `evaluated` is the static value that renders (#163).
#[test]
fn expression_syntax_errors_reach_the_reply() {
    let mut s = McpServer::new(Backend::headless(effectcraft_host::session()));
    call_json(&mut s, "execute_command", json!({"command": "comp.new", "params": {"name": "A", "width": 64, "height": 64}}));
    call_json(&mut s, "execute_command", json!({"command": "layer.newSolid", "params": {"name": "S", "color": "#ff0000", "width": 32, "height": 8}}));
    let at = |expr: &str| json!({"layer": "S", "path": "transform/rotation", "expression": expr});
    call_json(&mut s, "set_property", json!({"layer": "S", "path": "transform/rotation", "value": 30}));
    let set = call_json(&mut s, "set_property", at("thisIsBroken("));
    let got = call_json(&mut s, "get_property", json!({"layer": "S", "path": "transform/rotation"}));
    for r in [&set, &got] {
        assert_eq!((&r["expression"], &r["evaluated"]), (&json!("thisIsBroken("), &json!(30.0)), "{r}");
        assert!(r["expressionError"].as_str().unwrap().contains("SyntaxError"), "{r}");
    }
    // A runtime error and a valid expression report as before.
    let r = call_json(&mut s, "set_property", at("nope*2"));
    assert!(r["expressionError"].as_str().unwrap().contains("nope is not defined"), "{r}");
    let r = call_json(&mut s, "set_property", at("60"));
    assert_eq!((&r["evaluated"], r.get("expressionError")), (&json!(60.0), None), "{r}");
}

/// Regression for #258: a dirty headless project must survive an MCP disconnect.
#[test]
fn headless_autosave_on_eof_preserves_unsaved_project() {
    let dir = std::env::temp_dir().join(format!("ec-mcp-autosave-eof-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut s = server().with_autosave(&dir).unwrap();
    let input = [
        json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "execute_command", "arguments": {"command": "comp.new", "params": {"name": "Keep my work", "width": 320, "height": 180}}}}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "execute_command", "arguments": {"command": "layer.newText", "params": {"text": "Unsaved title"}}}}),
    ].iter().map(|v| v.to_string() + "\n").collect::<String>();
    let mut output = Vec::new();
    s.serve(std::io::Cursor::new(input), &mut output).unwrap();
    let path = s.backend().session().unwrap().autosave.last_path.clone();
    assert!(path.is_some(), "disconnect discarded the dirty project without an auto-save");
    let path = path.unwrap();
    let mut fresh = server();
    call_json(&mut fresh, "open_project", json!({"path": path}));
    let comp = call_json(&mut fresh, "get_comp", json!({"comp": "Keep my work"}));
    assert_eq!(comp["layers"].as_array().unwrap().len(), 1);
    assert!(s.backend().session().unwrap().is_dirty(), "an auto-save must not mark the original project saved");
    std::fs::remove_dir_all(dir).unwrap();
}

fn autosave_test_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("ec-mcp-autosave-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn autosave_status(s: &mut McpServer) -> Value {
    rpc(s, 1, "initialize", json!({}))["_meta"]["effectcraftAutoSave"].clone()
}

#[test]
fn autosave_is_durable_before_reply_and_queries_do_not_rotate() {
    let dir = autosave_test_dir("durable");
    let mut s = server().with_autosave(&dir).unwrap();
    call_json(&mut s, "execute_command", json!({"command": "comp.new", "params": {"name": "Durable"}}));
    let first = autosave_status(&mut s);
    let path = first["latestPath"].as_str().unwrap();
    assert!(std::fs::read_to_string(path).unwrap().contains("Durable"));
    let summary = call_json(&mut s, "get_project", json!({}));
    assert_eq!(summary["autosave"]["latestPath"], path);
    assert_eq!(summary["path"], Value::Null);
    assert_eq!(summary["dirty"], true);
    assert_eq!(autosave_status(&mut s)["latestPath"], path);
    assert!(s.backend().session().unwrap().config.is_none());
    drop(s); // Abrupt process loss has no EOF cleanup; the checkpoint already exists.
    let mut restarted = server().with_autosave(&dir).unwrap();
    let init = rpc(&mut restarted, 1, "initialize", json!({}));
    // The instructions carry the auto-save state as JSON, where a Windows path's backslashes
    // are escaped.
    assert!(init["instructions"].as_str().unwrap().contains(&Value::from(path).to_string()));
    assert_eq!(init["_meta"]["effectcraftAutoSave"]["previousSessions"][0]["autosave"], path);
    call_json(&mut restarted, "open_project", json!({"path": path}));
    assert_eq!(call_json(&mut restarted, "get_project", json!({}))["items"][0]["name"], "Durable");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn autosave_errors_preserve_tool_success_retry_and_fail_shutdown() {
    let dir = autosave_test_dir("write-error");
    let mut s = server().with_autosave(&dir).unwrap();
    let folder = std::path::PathBuf::from(autosave_status(&mut s)["folder"].as_str().unwrap());
    std::fs::remove_dir(&folder).unwrap();
    std::fs::write(&folder, "blocked by file").unwrap();
    let (content, failed) = call(&mut s, "execute_command", json!({"command": "comp.new", "params": {"name": "Still in memory"}}));
    assert!(!failed, "the edit succeeded even though its checkpoint failed");
    assert!(content.iter().any(|c| c["text"].as_str().unwrap_or("").contains("Warning:")));
    assert!(s.backend().session().unwrap().is_dirty());
    assert!(autosave_status(&mut s)["error"].as_str().unwrap().contains("failed"));
    let error = s.serve(&b""[..], Vec::new()).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::Other);
    assert!(error.to_string().contains("MCP auto-save"));
    std::fs::remove_file(&folder).unwrap();
    // Even a query retries the outstanding dirty revision.
    let summary = call_json(&mut s, "get_project", json!({}));
    assert_eq!(summary["autosave"]["error"], Value::Null);
    let path = summary["autosave"]["latestPath"].as_str().unwrap();
    assert!(std::fs::read_to_string(path).unwrap().contains("Still in memory"));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn autosave_keeps_sessions_and_desktop_recovery_separate() {
    let dir = autosave_test_dir("isolated");
    let desktop_save = dir.join(effectcraft_engine::autosave::AUTOSAVE_FOLDER).join("Untitled Project auto-save 1.ecproj");
    std::fs::create_dir_all(desktop_save.parent().unwrap()).unwrap();
    std::fs::write(&desktop_save, "desktop backup").unwrap();
    std::fs::write(dir.join("session.lock"), "desktop sentinel").unwrap();
    let mut a = server().with_autosave(&dir).unwrap();
    let mut b = server().with_autosave(&dir).unwrap();
    assert_ne!(autosave_status(&mut a)["folder"], autosave_status(&mut b)["folder"]);
    for index in 0..7 {
        for (s, name) in [(&mut a, "A"), (&mut b, "B")] {
            call_json(s, "execute_command", json!({"command": "comp.new", "params": {"name": format!("{name}{index}")}}));
        }
    }
    for (s, mine, other) in [(&mut a, "A6", "B6"), (&mut b, "B6", "A6")] {
        let status = autosave_status(s);
        let json = std::fs::read_to_string(status["latestPath"].as_str().unwrap()).unwrap();
        assert!(json.contains(mine));
        assert!(!json.contains(other));
        let folder = std::path::Path::new(status["folder"].as_str().unwrap());
        assert_eq!(effectcraft_engine::autosave::existing(folder, "Untitled Project").len(), 5);
    }
    assert_eq!(std::fs::read_to_string(desktop_save).unwrap(), "desktop backup");
    assert_eq!(std::fs::read_to_string(dir.join("session.lock")).unwrap(), "desktop sentinel");
    assert!(!dir.join("prefs.json").exists());
    assert!(!dir.join("shortcuts.json").exists());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn autosave_marks_saved_or_undone_work_clean_without_losing_its_path() {
    let dir = autosave_test_dir("clean");
    let mut s = server().with_autosave(&dir).unwrap();
    call_json(&mut s, "execute_command", json!({"command": "comp.new", "params": {"name": "Undo me"}}));
    let status = autosave_status(&mut s);
    let folder = std::path::Path::new(status["folder"].as_str().unwrap());
    call_json(&mut s, "undo", json!({}));
    let manifest: Value = serde_json::from_str(&std::fs::read_to_string(folder.join("session.json")).unwrap()).unwrap();
    assert_eq!(manifest["dirty"], false);
    call_json(&mut s, "redo", json!({}));
    let path = autosave_status(&mut s)["latestPath"].clone();
    call_json(&mut s, "save_project", json!({"path": dir.join("Saved.ecproj")}));
    assert_eq!(autosave_status(&mut s)["latestPath"], path, "save resets the engine bookkeeping but the server remembers the recovery file");
    let manifest: Value = serde_json::from_str(&std::fs::read_to_string(folder.join("session.json")).unwrap()).unwrap();
    assert_eq!(manifest["dirty"], false);
    let mut next = server().with_autosave(&dir).unwrap();
    assert!(autosave_status(&mut next)["previousSessions"].as_array().unwrap().is_empty());
    std::fs::remove_dir_all(dir).unwrap();
}

/// A reply that cannot be written ends `serve` with the write error, even while stdin stays open
/// (the client is gone but never closed its end): the reader thread must not be waited for.
#[test]
fn broken_output_returns_while_stdin_stays_open() {
    struct Broken;
    impl Write for Broken {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::ErrorKind::BrokenPipe.into())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let (in_r, mut in_w) = std::io::pipe().unwrap();
    writeln!(in_w, "{}", json!({"jsonrpc": "2.0", "id": 1, "method": "ping"})).unwrap();
    let (done_tx, done) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = done_tx.send(server().serve(BufReader::new(in_r), Broken));
    });
    let result = done.recv_timeout(std::time::Duration::from_secs(10)).expect("serve must return while stdin is still open");
    assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::BrokenPipe);
    drop(in_w);
}

#[test]
fn autosave_flushes_on_read_errors_and_broken_output() {
    struct Broken;
    impl Write for Broken {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::ErrorKind::BrokenPipe.into())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let dir = autosave_test_dir("transports");
    for invalid_input in [true, false] {
        let mut s = server().with_autosave(&dir).unwrap();
        // Simulate an edit whose client went away before it received a tool response.
        s.backend().exec("comp.new", json!({"name": "Transport failure"})).unwrap();
        let error = if invalid_input {
            s.serve(&b"\xff\n"[..], Vec::new()).unwrap_err()
        } else {
            s.serve(&b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n"[..], Broken).unwrap_err()
        };
        assert_eq!(error.kind(), if invalid_input { std::io::ErrorKind::InvalidData } else { std::io::ErrorKind::BrokenPipe });
        let status = autosave_status(&mut s);
        assert!(std::fs::read_to_string(status["latestPath"].as_str().unwrap()).unwrap().contains("Transport failure"));
    }
    std::fs::remove_dir_all(dir).unwrap();
}

fn fake_render_frame(session: &Session, params: &Value) -> Value {
    let png = crate::encode_png(4, 2, vec![255; 32], 0).unwrap();
    if params["write"] == true {
        let Some(path) = params["path"].as_str() else { return json!({"ok": false, "error": "missing output path"}) };
        if let Err(error) = session.write_output(path, &png) {
            return json!({"ok": false, "error": error.to_string()});
        }
    }
    let mut result = json!({"comp": 1, "time": 0.5, "width": 4, "height": 2, "png": base64::encode(&png)});
    if params["write"] == true {
        result["path"] = params["path"].clone();
    }
    json!({"ok": true, "result": result})
}

/// A fake desktop control channel: answers `engine.execute` from a real session, and canned
/// `render.frame` / `ui.screenshot` replies.
fn fake_app() -> u16 {
    fake_app_with(fake_render_frame)
}

/// [`fake_app`], answering `render.frame` with `render_frame`.
fn fake_app_with(render_frame: fn(&Session, &Value) -> Value) -> u16 {
    fake_app_logged(render_frame, None)
}

/// [`fake_app_with`], appending every request it receives (`{id, method, params}`) to `log`.
fn fake_app_logged(render_frame: fn(&Session, &Value) -> Value, log: Option<std::sync::Arc<std::sync::Mutex<Vec<Value>>>>) -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        let (stream, _) = l.accept().unwrap();
        let mut out = stream.try_clone().unwrap();
        let mut session = Session::default();
        for line in BufReader::new(stream).lines() {
            let msg: Value = serde_json::from_str(&line.unwrap()).unwrap();
            if let Some(log) = &log {
                log.lock().unwrap().push(msg.clone());
            }
            let p = &msg["params"];
            let reply = match msg["method"].as_str().unwrap() {
                "engine.execute" => match session.execute(p["command"].as_str().unwrap(), p["params"].clone()) {
                    Ok(v) => json!({"ok": true, "result": v}),
                    Err(e) => json!({"ok": false, "error": e.to_string()}),
                },
                "render.frame" => render_frame(&session, p),
                "ui.screenshot" => {
                    let png = crate::encode_png(8, 8, vec![128; 256], 0).unwrap();
                    match p["path"].as_str() {
                        Some(path) => {
                            std::fs::write(path, png).unwrap();
                            json!({"ok": true, "result": {"path": path}})
                        }
                        // `base64: true`: the PNG inline, as the app answers it.
                        None if p["base64"] == true => json!({"ok": true, "result": {"png": base64::encode(&png)}}),
                        None => json!({"ok": false, "error": "ui.screenshot: give `path` or `base64`"}),
                    }
                }
                "ui.key" => json!({"ok": true, "result": null}),
                m => json!({"ok": false, "error": format!("unknown method `{m}`")}),
            };
            let mut reply = reply;
            reply["id"] = msg["id"].clone();
            writeln!(out, "{reply}").unwrap();
        }
    });
    port
}

#[test]
fn bridge_forwards_to_control_channel() {
    let port = fake_app();
    let mut s = McpServer::new(Backend::bridge(&port.to_string(), crate::SignIn::None).unwrap());
    let r = rpc(&mut s, 1, "initialize", json!({}));
    assert!(r["serverInfo"]["title"].as_str().unwrap().contains("bridge"));
    let names: Vec<String> =
        rpc(&mut s, 2, "tools/list", json!({}))["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap().to_string()).collect();
    assert!(names.iter().any(|n| n == "screenshot") && names.iter().any(|n| n == "ui_click"));

    call_json(&mut s, "execute_command", json!({"command": "comp.new", "params": {"name": "B", "width": 64, "height": 64}}));
    assert_eq!(call_json(&mut s, "get_comp", json!({}))["name"], "B");

    let (c, err) = call(&mut s, "render_frame", json!({}));
    assert!(!err, "{c:?}");
    assert_eq!(png_size(&base64::decode(c[0]["data"].as_str().unwrap()).unwrap()), Some((4, 2)));

    let (c, err) = call(&mut s, "screenshot", json!({"max_side": 4}));
    assert!(!err, "{c:?}");
    assert_eq!(png_size(&base64::decode(c[0]["data"].as_str().unwrap()).unwrap()), Some((4, 4)));

    assert!(!call(&mut s, "ui_key", json!({"key": "Space"})).1);
    let (c, err) = call(&mut s, "control", json!({"method": "ui.nope"}));
    assert!(err && c[0]["text"].as_str().unwrap().contains("unknown method"));
}

#[test]
fn bridge_rejects_non_loopback() {
    assert!(Backend::bridge("10.0.0.1:9877", crate::SignIn::None).is_err());
    assert!(Backend::bridge("localhost:9877", crate::SignIn::None).is_ok());
}

/// The app applies the first request but loses its reply. The next connection can be either
/// an automatic retry or an explicit follow-up; the returned counts distinguish them.
fn lost_reply_server(first_reply: Option<&'static str>) -> (String, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let worker = std::thread::spawn(move || {
        let mut session = Session::default();
        let mut mutations = 0;
        for attempt in 0..2 {
            let (stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(std::time::Duration::from_secs(5))).unwrap();
            let mut output = stream.try_clone().unwrap();
            let mut input = String::new();
            BufReader::new(stream).read_line(&mut input).unwrap();
            let request: Value = serde_json::from_str(&input).unwrap();
            let result = if request["method"] == "engine.execute" {
                mutations += 1;
                if request["params"]["command"] == "script.run" {
                    effectcraft_script::install(&mut session);
                }
                session.execute(request["params"]["command"].as_str().unwrap(), request["params"]["params"].clone()).unwrap()
            } else if request["method"] == "ui.inspect" || (request["method"] == "ui.playback" && request["params"]["action"] == "status") {
                json!({"mutations": mutations, "requests": attempt + 1, "comps": session.project.comps().count()})
            } else {
                mutations += 1;
                json!({"mutations": mutations})
            };
            if attempt == 1 {
                writeln!(output, "{}", json!({"id": request["id"], "ok": true, "result": result})).unwrap();
            } else if let Some(reply) = first_reply {
                writeln!(output, "{reply}").unwrap();
            }
        }
    });
    (addr, worker)
}

#[test]
fn bridge_does_not_replay_a_mutation_when_its_reply_is_lost() {
    let (addr, worker) = lost_reply_server(None);
    let mut backend = Backend::bridge(&addr, crate::SignIn::None).unwrap();
    let error = backend.exec("comp.new", json!({"width": 64, "height": 48, "duration": 1})).unwrap_err();
    assert!(error.to_string().contains("outcome is unknown"), "{error}");
    let state = backend.control("ui.inspect", json!({})).unwrap();
    assert_eq!(state["mutations"], 1, "the first command was applied exactly once");
    assert_eq!(state["comps"], 1);
    worker.join().unwrap();
}

#[test]
fn bridge_retries_read_only_queries_after_a_lost_reply() {
    let (addr, worker) = lost_reply_server(None);
    let mut backend = Backend::bridge(&addr, crate::SignIn::None).unwrap();
    let state = backend.control("ui.inspect", json!({})).unwrap();
    assert_eq!(state["requests"], 2);
    assert_eq!(state["mutations"], 0);
    worker.join().unwrap();
}

/// A server timeout is not a script rollback: the same project survives a follow-up query.
#[test]
fn bridge_script_server_timeout_reports_unknown_outcome_without_replaying() {
    let (addr, worker) = lost_reply_server(Some(r#"{"id":1,"ok":false,"error":"timeout"}"#));
    let mut backend = Backend::bridge(&addr, crate::SignIn::None).unwrap();
    let error = backend
        .exec(
            "script.run",
            json!({"code":
                "app.beginUndoGroup('Title'); var c = app.project.items.addComp('Title', 640, 360, 1, 5, 30); \
                 for (var i=0; i<12; i++) { var t=c.layers.addText('Line '+i); \
                 var p=t.property('ADBE Transform Group').property('ADBE Opacity'); \
                 p.setValueAtTime(0,0); p.setValueAtTime(1,100); } app.endUndoGroup(); c.numLayers;"
            }),
        )
        .unwrap_err();
    assert!(error.to_string().contains("outcome is unknown"), "{error}");
    let state = backend.control("ui.inspect", json!({})).unwrap();
    assert_eq!(state["mutations"], 1, "a timed-out script must not be replayed");
    assert_eq!(state["comps"], 1, "the timeout must not replace or roll back the project");
    worker.join().unwrap();
}

#[test]
fn bridge_reports_unknown_outcome_after_a_malformed_mutation_reply() {
    let (addr, worker) = lost_reply_server(Some("{invalid reply"));
    let mut backend = Backend::bridge(&addr, crate::SignIn::None).unwrap();
    let error = backend.exec("comp.new", json!({"width": 64, "height": 48, "duration": 1})).unwrap_err();
    let message = error.to_string();
    assert!(message.contains("outcome is unknown") && message.contains("bad reply"), "{message}");
    assert_eq!(backend.control("ui.inspect", json!({})).unwrap()["comps"], 1);
    worker.join().unwrap();
}

#[test]
fn bridge_does_not_assume_an_unknown_method_is_read_only() {
    let (addr, worker) = lost_reply_server(None);
    let mut backend = Backend::bridge(&addr, crate::SignIn::None).unwrap();
    let error = backend.control("future.customOperation", json!({})).unwrap_err();
    assert!(error.to_string().contains("outcome is unknown"), "{error}");
    assert_eq!(backend.control("ui.inspect", json!({})).unwrap()["mutations"], 1);
    worker.join().unwrap();
}

#[test]
fn bridge_playback_edits_and_default_toggle_are_not_replayed() {
    for params in [json!({}), json!({"action": "stop"})] {
        let (addr, worker) = lost_reply_server(None);
        let mut backend = Backend::bridge(&addr, crate::SignIn::None).unwrap();
        let error = backend.control("ui.playback", params).unwrap_err();
        assert!(error.to_string().contains("outcome is unknown"), "{error}");
        assert_eq!(backend.control("ui.inspect", json!({})).unwrap()["mutations"], 1);
        worker.join().unwrap();
    }
}

#[test]
fn bridge_playback_status_can_be_retried() {
    let (addr, worker) = lost_reply_server(None);
    let mut backend = Backend::bridge(&addr, crate::SignIn::None).unwrap();
    let state = backend.control("ui.playback", json!({"action": "status"})).unwrap();
    assert_eq!(state["requests"], 2);
    assert_eq!(state["mutations"], 0);
    worker.join().unwrap();
}

#[test]
fn bridge_connect_failure_can_be_retried_when_the_app_starts() {
    let reserved = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = reserved.local_addr().unwrap();
    drop(reserved);
    let mut backend = Backend::bridge(&addr.to_string(), crate::SignIn::None).unwrap();
    let error = backend.control("ui.inspect", json!({})).unwrap_err();
    assert!(error.to_string().contains("cannot connect"), "{error}");
    assert!(!error.to_string().contains("outcome is unknown"), "nothing was sent");
    let listener = TcpListener::bind(addr).unwrap();
    let worker = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        stream.set_read_timeout(Some(std::time::Duration::from_secs(5))).unwrap();
        let mut output = stream.try_clone().unwrap();
        let mut input = String::new();
        BufReader::new(stream).read_line(&mut input).unwrap();
        let request: Value = serde_json::from_str(&input).unwrap();
        writeln!(output, "{}", json!({"id": request["id"], "ok": true, "result": {"ready": true}})).unwrap();
    });
    assert_eq!(backend.control("ui.inspect", json!({})).unwrap()["ready"], true);
    worker.join().unwrap();
}

#[test]
fn script_ui_lists_reads_and_clicks_a_dialog() {
    let mut sess = Session::default();
    effectcraft_script::install(&mut sess);
    let mut s = McpServer::new(Backend::headless(sess));
    let code = "var d = new Window('dialog', 'Ask'); var g = d.add('group'); g.add('button', undefined, 'OK', {name: 'ok'}); \
                if (d.show() == 1) app.project.items.addComp('Answered', 64, 64, 1, 1, 24); 'done'";
    let r = call_json(&mut s, "run_script", json!({"code": code}));
    assert_eq!(r["waiting"], json!(true), "{r}");
    let list = call_json(&mut s, "script_ui", json!({}));
    assert_eq!(list[0]["title"], "Ask");
    let tree = call_json(&mut s, "script_ui", json!({"action": "get"}));
    assert_eq!(tree["root"]["children"][0]["children"][0]["name"], "ok");
    let r = call_json(&mut s, "script_ui", json!({"action": "click", "widget": "ok"}));
    assert_eq!(r["result"], json!("done"), "{r}");
}

#[test]
fn run_script_round_trip() {
    let mut sess = Session::default();
    effectcraft_script::install(&mut sess);
    let mut s = McpServer::new(Backend::headless(sess));
    let r = call_json(
        &mut s,
        "run_script",
        json!({"code": "var c = app.project.items.addComp('Scripted', 320, 180, 1, 2, 24);\nc.layers.addText('Hi');\nwriteLn('made ' + c.name);\nc.numLayers"}),
    );
    assert_eq!(r["ok"], json!(true), "{r}");
    assert_eq!(r["result"], json!(1));
    assert_eq!(r["output"], json!("made Scripted"));
    // The edit is visible to the other tools.
    let p = call_json(&mut s, "get_project", json!({}));
    assert!(p.to_string().contains("Scripted"), "{p}");
    // Errors come back with their line.
    let r = call_json(&mut s, "run_script", json!({"code": "var a = 1;\nundefinedFn();", "name": "bad.jsx"}));
    assert_eq!(r["ok"], json!(false));
    assert_eq!(r["error"]["line"], json!(2));
    assert_eq!(r["error"]["file"], json!("bad.jsx"));
    // Without a scripting engine the command explains itself.
    let mut bare = server();
    let (c, err) = call(&mut bare, "run_script", json!({"code": "1"}));
    assert!(err && c[0]["text"].as_str().unwrap().contains("not available"), "{c:?}");
}

/// The agent-interface audit (MCP side): every registered engine command is listed by
/// `list_commands` with a label, params doc and JSON Schema, described by `describe_command`,
/// and routed by `execute_command` (an unknown parameter is rejected by that very command
/// without running it).
#[test]
fn every_engine_command_is_reachable_over_mcp() {
    let mut s = server();
    let tools = rpc(&mut s, 1, "tools/list", json!({}))["tools"].as_array().unwrap().clone();
    let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    for want in ["list_commands", "describe_command", "execute_command", "add_effect", "list_effects", "get_state", "render_frame", "get_layer", "set_property"]
    {
        assert!(names.contains(&want), "{want}");
    }
    let listed = call_json(&mut s, "list_commands", json!({"schemas": true}));
    let listed: std::collections::HashMap<&str, &Value> = listed.as_array().unwrap().iter().map(|c| (c["id"].as_str().unwrap(), c)).collect();
    let specs = effectcraft_engine::command_specs();
    assert_eq!(listed.len(), specs.len());
    for spec in specs {
        let c = listed.get(spec.id).unwrap_or_else(|| panic!("{} not listed", spec.id));
        assert!(!spec.label.trim().is_empty(), "{}: no label", spec.id);
        assert!(spec.params.trim_start().starts_with('{'), "{}: params doc {:?}", spec.id, spec.params);
        assert_eq!(c["schema"]["type"], "object", "{}", spec.id);
        assert!(c["schema"]["properties"].is_object(), "{}", spec.id);
        let d = call_json(&mut s, "describe_command", json!({"command": spec.id}));
        assert_eq!(d["schema"], c["schema"], "{}", spec.id);
        let (content, err) = call(&mut s, "execute_command", json!({"command": spec.id, "params": {"__audit": 1}}));
        let text = content[0]["text"].as_str().unwrap_or_default();
        assert!(err && text.contains("unknown parameter") && text.contains(spec.id), "{}: {text}", spec.id);
    }
}

/// `compact: true` shrinks the listings for MCP clients' tool-result limits (#2020): commands with
/// only `id` and `label`, effects with only `id`, `name` and `category`.
#[test]
fn compact_listings_keep_only_ids_and_names() {
    let mut s = server();
    let cmds = call_json(&mut s, "list_commands", json!({"filter": "layer.new", "compact": true}));
    assert!(cmds.as_array().unwrap().contains(&json!({"id": "layer.newSolid", "label": "Solid..."})), "{cmds}");
    let fx = call_json(&mut s, "list_effects", json!({"filter": "gaussian", "compact": true}));
    assert!(fx.as_array().unwrap().contains(&json!({"id": "ec.blur.gaussian", "name": "Gaussian Blur", "category": "Blur & Sharpen"})), "{fx}");
    let check = |s: &mut McpServer, tool: &str, args: Value, keys: &[&str]| {
        let full = call_json(s, tool, args.clone());
        let want: Value = full.as_array().unwrap().iter().map(|e| Value::Object(keys.iter().map(|&k| (k.to_string(), e[k].clone())).collect())).collect();
        let mut compact = args.clone();
        compact["compact"] = json!(true);
        assert_eq!(call_json(s, tool, compact), want, "{tool} {args}");
    };
    for args in [json!({}), json!({"filter": "layer.new"}), json!({"schemas": true})] {
        check(&mut s, "list_commands", args.clone(), &["id", "label"]);
    }
    check(&mut s, "list_effects", json!({}), &["id", "name", "category"]);
    check(&mut s, "list_effects", json!({"filter": "gaussian"}), &["id", "name", "category"]);
    let text = |s: &mut McpServer, tool: &str, args: Value| call(s, tool, args).0[0]["text"].as_str().unwrap().to_string();
    for (tool, ratio) in [("list_commands", 2), ("list_effects", 10)] {
        let full = text(&mut s, tool, json!({}));
        assert_eq!(text(&mut s, tool, json!({"compact": false})), full, "{tool}");
        let compact = text(&mut s, tool, json!({"compact": true})).len();
        assert!(compact * ratio < full.len(), "{tool}: {compact} of {} bytes", full.len());
    }
}

#[test]
fn high_level_tools_add_effect_and_report_state() {
    let mut s = server();
    call_json(&mut s, "execute_command", json!({"command": "comp.new", "params": {"name": "A", "width": 64, "height": 48, "duration": 1}}));
    let l = call_json(&mut s, "execute_command", json!({"command": "layer.newSolid", "params": {"color": "#808080"}}))["layer"].clone();
    let fx = call_json(&mut s, "list_effects", json!({"filter": "gaussian"}));
    assert!(fx.as_array().unwrap().iter().any(|e| e["id"] == "ec.blur.gaussian" && e["gpu"].is_boolean()), "{fx}");
    let r = call_json(&mut s, "add_effect", json!({"layer": l, "effect": "Gaussian Blur", "values": {"blurriness": 7}}));
    assert_eq!(r["path"], "effects/#1", "{r}");
    assert!(r["params"].as_array().unwrap().iter().any(|p| p["path"] == "effects/#1/blurriness" && p["value"] == 7.0), "{r}");
    let r = call_json(&mut s, "add_effect", json!({"layer": l, "effect": "ec.color.levels"}));
    assert_eq!(r["path"], "effects/#2", "{r}");
    let p = call_json(&mut s, "get_property", json!({"layer": l, "path": "effects/#1/blurriness"}));
    assert_eq!(p["value"], 7.0, "{p}");
    let st = call_json(&mut s, "get_state", json!({}));
    assert!(st["state"].is_object() && st["app"]["commands"].as_u64().unwrap() > 500, "{st}");
    assert!(st["app"]["effects"]["total"].as_u64().unwrap() > 200, "{st}");
    let (c, err) = call(&mut s, "add_effect", json!({"layer": l, "effect": "No Such Effect"}));
    assert!(err && c[0]["text"].as_str().unwrap().contains("unknown effect"), "{c:?}");
}

/// add_effect is one undo step, and a call that fails leaves the layer and the history as they
/// were (#175).
#[test]
fn add_effect_is_one_undo_step_and_all_or_nothing() {
    let mut s = server();
    call_json(&mut s, "execute_command", json!({"command": "comp.new", "params": {"name": "A", "width": 64, "height": 64}}));
    call_json(&mut s, "execute_command", json!({"command": "layer.newSolid", "params": {"name": "S", "color": "#ff0000"}}));
    let undo = |s: &mut McpServer| call_json(s, "get_project", json!({}))["undo"].as_array().unwrap().clone();
    let effects = |s: &mut McpServer| {
        let l = call_json(s, "get_layer", json!({"layer": "S", "flat": true}));
        l["properties"].as_array().unwrap().iter().filter(|p| p["path"].as_str().unwrap().starts_with("effects/")).count()
    };
    let before = undo(&mut s);
    let (c, err) = call(&mut s, "add_effect", json!({"layer": "S", "effect": "Gaussian Blur", "values": {"blurriness": 8, "repeatEdgePixels": true}}));
    assert!(err && c[0]["text"].as_str().unwrap().contains("effects/#1/repeatEdgePixels"), "{c:?}");
    assert_eq!((undo(&mut s), effects(&mut s)), (before.clone(), 0), "nothing applied");
    // The corrected retry lands at #1, in one undo step named like effect.apply's.
    let r = call_json(&mut s, "add_effect", json!({"layer": "S", "effect": "Gaussian Blur", "values": {"blurriness": 8, "repeatEdge": true}}));
    assert_eq!((&r["path"], &r["set"]), (&json!("effects/#1"), &json!(["effects/#1/blurriness", "effects/#1/repeatEdge"])), "{r}");
    let after = undo(&mut s);
    assert_eq!(after.len(), before.len() + 1, "{after:?}");
    assert_eq!(after.last(), Some(&json!("Apply Gaussian Blur")));
    call_json(&mut s, "undo", json!({}));
    assert_eq!((undo(&mut s), effects(&mut s)), (before, 0), "one undo removes the effect and its values");
}

#[test]
fn list_fonts_lists_families_with_styles() {
    let mut s = server();
    let all = call_json(&mut s, "list_fonts", json!({}));
    let fams = all["families"].as_array().unwrap();
    assert!(fams.iter().any(|f| f["family"] == "Inter" && f["origin"] == "bundled"), "{all}");
    let one = call_json(&mut s, "list_fonts", json!({"query": "jetbrains"}));
    let matched = one["families"].as_array().unwrap();
    assert_eq!(one["count"].as_u64(), Some(matched.len() as u64), "{one}");
    assert!(matched.iter().all(|f| f["family"].as_str().unwrap().to_lowercase().contains("jetbrains")), "{one}");
    assert!(matched.len() < fams.len(), "the query filters: {one}");
    let var = call_json(&mut s, "list_fonts", json!({"variable": true}));
    let listed = var["families"].as_array().unwrap();
    assert!(listed.iter().all(|f| f["variable"] == true && f["family"] != "Inter"), "{var}");
}

#[test]
fn trained_models_over_mcp() {
    let mut s = server();
    for (prefix, id) in [("roto", "mobilesam"), ("face", "mediapipe-face")] {
        let list = call_json(&mut s, "execute_command", json!({"command": format!("{prefix}.models"), "params": {}}));
        let models = list["models"].as_array().unwrap();
        assert!(models.iter().any(|m| m["id"] == id && m["installed"] == false), "{list}");
        let r = call_json(&mut s, "execute_command", json!({"command": format!("{prefix}.model.select"), "params": {"id": id}}));
        assert_eq!(r["model"], id);
        let (c, err) = call(&mut s, "execute_command", json!({"command": format!("{prefix}.model.select"), "params": {"id": "nope"}}));
        assert!(err && c[0]["text"].as_str().unwrap().contains("unknown model"), "{c:?}");
    }
}

/// docs/agents.md's Tools table lists every tool, and an entry that lists arguments lists every
/// argument the tool's input schema accepts (#137).
#[test]
fn agents_doc_tools_table_is_current() {
    // (Checkouts may have CRLF line endings.)
    let doc = include_str!("../../../docs/agents.md").replace("\r\n", "\n");
    let table: String = doc.split("### Tools").nth(1).and_then(|t| t.split("\n\n").nth(1)).unwrap_or_default().to_string();
    assert!(table.starts_with("| Tool |"), "no Tools table");
    let mut missing = vec![];
    for t in crate::tools::catalogue() {
        // `name` (no arguments) or `name {a, b?, …}`.
        let Some(at) = table.find(&format!("`{}", t.name)).filter(|i| {
            let rest = &table[i + 1 + t.name.len()..];
            rest.starts_with('`') || rest.starts_with(" {")
        }) else {
            missing.push(format!("{}: no entry", t.name));
            continue;
        };
        let rest = &table[at + 1 + t.name.len()..];
        if !rest.starts_with(" {") {
            continue;
        }
        let args = rest.split("}`").next().unwrap_or_default();
        let schema = t.input_schema();
        for prop in schema["properties"].as_object().into_iter().flat_map(|p| p.keys()) {
            if !args.split(|c: char| !(c.is_alphanumeric() || c == '_')).any(|w| w == prop) {
                missing.push(format!("{}: argument `{prop}`", t.name));
            }
        }
    }
    assert!(missing.is_empty(), "docs/agents.md's Tools table is missing: {missing:#?}");
}

#[test]
fn autosave_checkpoints_batch_and_partially_failed_tools() {
    let dir = autosave_test_dir("partial");
    let mut s = server().with_autosave(&dir).unwrap();
    let msgs = json!([
        {"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"execute_command","arguments":{"command":"comp.new","params":{"name":"Batch"}}}},
        {"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"execute_command","arguments":{"command":"layer.newText","params":{"text":"Batch title"}}}}
    ]);
    let reply = s.handle(&msgs).unwrap();
    assert_eq!(reply.as_array().unwrap().len(), 2);
    let (_, failed) = call(&mut s, "add_keyframe", json!({"layer":"#1","path":"transform/opacity","keys":[{"time":0,"value":37}],"interpolation":"invalid"}));
    assert!(failed, "the key was added, then the interpolation failed");
    let status = autosave_status(&mut s);
    let mut recovered = server();
    call_json(&mut recovered, "open_project", json!({"path":status["latestPath"]}));
    let prop = call_json(&mut recovered, "get_property", json!({"layer":"#1","path":"transform/opacity"}));
    assert_eq!(prop["keys"].as_array().unwrap().len(), 1);
    assert_eq!(prop["keys"][0]["value"], 37.0);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn autosave_isolation_also_applies_to_engine_autosaves_and_preference_changes() {
    let dir = autosave_test_dir("engine-save");
    let desktop = dir.join("DesktopCustom");
    std::fs::create_dir_all(&desktop).unwrap();
    std::fs::write(desktop.join("Untitled Project auto-save 1.ecproj"), "desktop backup").unwrap();
    let mut session = Session::default();
    session.prefs.auto_save.location = "custom".into();
    session.prefs.auto_save.folder = desktop.to_string_lossy().into_owned();
    let mut s = McpServer::new(Backend::headless(session)).with_autosave(&dir).unwrap();
    call_json(&mut s, "execute_command", json!({"command":"comp.new","params":{"name":"Isolated"}}));
    let status = autosave_status(&mut s);
    let explicit = call_json(&mut s, "execute_command", json!({"command":"file.autoSave"}));
    assert!(std::path::Path::new(explicit["path"].as_str().unwrap()).starts_with(status["folder"].as_str().unwrap()));
    assert_eq!(autosave_status(&mut s)["latestPath"], explicit["path"]);
    // The host override survives preference edits even within a single batch tool call.
    call_json(
        &mut s,
        "batch",
        json!({"steps":[
            {"command":"prefs.set","params":{"values":{"autoSave.location":"custom","autoSave.folder":desktop.to_string_lossy()}}},
            {"command":"file.autoSave","params":{}}
        ]}),
    );
    call_json(&mut s, "save_project", json!({"path":dir.join("Named.ecproj")}));
    call_json(&mut s, "execute_command", json!({"command":"layer.newText","params":{"text":"Latest isolated edit"}}));
    let current = autosave_status(&mut s);
    assert!(std::path::Path::new(current["latestPath"].as_str().unwrap()).starts_with(status["folder"].as_str().unwrap()));
    assert!(std::fs::read_to_string(current["latestPath"].as_str().unwrap()).unwrap().contains("Latest isolated edit"));
    let recovery = call_json(&mut s, "execute_command", json!({"command":"file.recoveryInfo"}));
    assert_eq!(recovery["folder"], status["folder"]);
    assert_eq!(std::fs::read_to_string(desktop.join("Untitled Project auto-save 1.ecproj")).unwrap(), "desktop backup");
    assert_eq!(std::fs::read_dir(&desktop).unwrap().count(), 2, "only the original desktop file and the MCP subfolder");
    std::fs::remove_dir_all(dir).unwrap();
}

/// #4364: a session confined to a write root keeps its checkpoints inside it, also when the
/// Auto-Save preferences name a custom folder elsewhere, and writes nothing into the settings
/// folder.
#[test]
fn a_confined_session_keeps_its_checkpoints_inside_its_write_root() {
    let dir = autosave_test_dir("confined");
    let (settings, write_root, custom) = (dir.join("settings"), dir.join("write-root"), dir.join("custom"));
    for d in [&settings, &write_root, &custom] {
        std::fs::create_dir_all(d).unwrap();
    }
    let mut session = Session::default();
    session.prefs.auto_save.location = "custom".into();
    session.prefs.auto_save.folder = custom.to_string_lossy().into_owned();
    let mut backend = Backend::headless(session);
    backend.confine(crate::confine::Confinement::new(&[], std::slice::from_ref(&write_root)).unwrap());
    let mut s = McpServer::new(backend).with_autosave(&settings).unwrap();
    // Each tool call that leaves unsaved work is checkpointed before its reply.
    call_json(&mut s, "execute_command", json!({"command":"comp.new","params":{"name":"Confined"}}));
    let inside = |p: &str| std::path::Path::new(p).canonicalize().unwrap().starts_with(write_root.canonicalize().unwrap());
    let status = autosave_status(&mut s);
    assert!(inside(status["folder"].as_str().unwrap()), "{status}");
    assert!(inside(status["latestPath"].as_str().expect("a checkpoint")), "{status}");
    let empty = |d: &std::path::Path| std::fs::read_dir(d).unwrap().next().is_none();
    assert!(empty(&settings) && empty(&custom), "nothing is written outside the write root");
    std::fs::remove_dir_all(dir).unwrap();
}

/// CodeRabbit on #4704: an `EffectCraft Auto-Save` link in the write root that leads outside it is
/// refused, so a confined session writes no checkpoint through it.
#[cfg(unix)]
#[test]
fn a_confined_autosave_folder_linked_outside_the_write_root_is_refused() {
    let dir = autosave_test_dir("confined-link");
    let (settings, write_root, outside) = (dir.join("settings"), dir.join("write-root"), dir.join("outside"));
    for d in [&settings, &write_root, &outside] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::os::unix::fs::symlink(&outside, write_root.join(effectcraft_engine::autosave::AUTOSAVE_FOLDER)).unwrap();
    let mut backend = Backend::headless(Session::default());
    backend.confine(crate::confine::Confinement::new(&[], std::slice::from_ref(&write_root)).unwrap());
    let refused = McpServer::new(backend).with_autosave(&settings);
    assert!(refused.is_err(), "the auto-save folder leads outside the write root");
    assert!(std::fs::read_dir(&outside).unwrap().next().is_none(), "nothing is written outside the write root");
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn autosave_non_utf8_path_returns_an_error_instead_of_panicking() {
    use std::os::unix::ffi::OsStringExt;
    let root = std::path::PathBuf::from(std::ffi::OsString::from_vec(b"/tmp/ec-mcp-\xff".to_vec()));
    let result = server().with_autosave(&root);
    assert!(matches!(result, Err(crate::Error::Other(message)) if message.contains("UTF-8")));
}

#[test]
fn core_tools_annotations_and_strict_keys() {
    let mut s = server();
    let tools = rpc(&mut s, 1, "tools/list", json!({}));
    let tools = tools["tools"].as_array().unwrap();
    for name in ["command_list", "command_run", "command_batch", "doc_inspect", "render_preview"] {
        assert!(tools.iter().any(|t| t["name"] == name), "missing {name}");
    }
    for t in tools {
        assert!(t["title"].as_str().is_some_and(|s| !s.is_empty()));
        for hint in ["readOnlyHint", "destructiveHint", "idempotentHint", "openWorldHint"] {
            assert!(t["annotations"][hint].is_boolean(), "{t}");
        }
        let msg = json!({"jsonrpc":"2.0", "id":2, "method":"tools/call", "params":{"name":t["name"], "arguments":{"typo_key":1}}});
        let reply = s.handle(&msg).unwrap();
        assert_eq!(reply["error"]["code"], -32602, "{reply}");
        assert!(reply["error"]["message"].as_str().unwrap().contains("typo_key"));
    }
    let r = call_json(&mut s, "command_run", json!({"id":"comp.new", "params":{"width":32,"height":32}}));
    assert!(r.is_object());
    let (content, err) = call(&mut s, "command_batch", json!({"steps":[{"id":"no.such.command"},{"id":"layer.newNull"}]}));
    assert!(err);
    let result: Value = serde_json::from_str(content[0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(result["completed"], 0);
    assert_eq!(result["failed"], 1);
    assert_eq!(result["results"].as_array().unwrap().len(), 1);
    let (content, err) = call(&mut s, "command_batch", json!({"stop_on_error":false,"steps":[{"id":"no.such.command"},{"id":"layer.newNull"}]}));
    assert!(err);
    let result: Value = serde_json::from_str(content[0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(result["completed"], 1);
    assert_eq!(result["failed"], 1);
    assert!(call_json(&mut s, "doc_inspect", json!({}))["activeComp"].is_object());
    assert!(!call(&mut s, "render_preview", json!({"max_side":16})).1);
}

#[test]
fn resources_match_tools_and_recover_after_parse_error() {
    let mut s = server();
    let bad: Value = serde_json::from_str(&s.handle_line("{broken").unwrap()).unwrap();
    assert_eq!(bad["error"]["code"], -32700);
    assert!(bad["id"].is_null());
    assert_eq!(rpc(&mut s, 1, "ping", json!({})), json!({}));
    let list = rpc(&mut s, 2, "resources/list", json!({}));
    for (uri, tool) in [("effectcraft://document", "doc_inspect"), ("effectcraft://commands", "command_list")] {
        assert!(list["resources"].as_array().unwrap().iter().any(|r| r["uri"] == uri));
        let r = rpc(&mut s, 3, "resources/read", json!({"uri":uri}));
        assert_eq!(r["contents"][0]["mimeType"], "application/json");
        let value: Value = serde_json::from_str(r["contents"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(value, call_json(&mut s, tool, json!({})));
    }
}

/// Rendering is a direct tool call, outside Session::execute's existing panic guard.
#[test]
fn render_panic_is_an_error_and_session_remains_usable() {
    use effectcraft_engine::{
        color::Label,
        project::{Footage, FootageKind, ItemId, ItemKind},
        raster::Image,
        render::FootageSource,
        time::Tick,
    };
    use std::sync::{Arc, Mutex};
    struct BrokenFootage(Mutex<bool>);
    impl FootageSource for BrokenFootage {
        fn frame(&self, _: ItemId, _: &Footage, _: Tick) -> Option<Arc<Image>> {
            let mut first = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if *first {
                *first = false;
                panic!("synthetic decoder failure");
            }
            Some(Arc::new(Image::new(16, 16)))
        }
    }
    let mut session = Session { footage: Arc::new(BrokenFootage(Mutex::new(true))), ..Default::default() };
    session.execute("comp.new", json!({"width":16,"height":16})).unwrap();
    let item = Arc::make_mut(&mut session.project).add_item(
        "synthetic",
        Label::Aqua,
        None,
        ItemKind::Footage(Footage { path: "synthetic.png".into(), kind: FootageKind::Still, width: 16, height: 16, has_video: true, ..Default::default() }),
    );
    session.execute("layer.addItem", json!({"item":item.0})).unwrap();
    let mut s = McpServer::new(Backend::headless(session));
    let (content, err) = call(&mut s, "render_frame", json!({}));
    assert!(err);
    assert!(content[0]["text"].as_str().unwrap().contains("synthetic decoder failure"));
    assert_eq!(rpc(&mut s, 2, "ping", json!({})), json!({}));
    assert!(!call(&mut s, "render_frame", json!({})).1);
}

/// MCP 2026-07-28 ("modern") clients declare their revision per request in `_meta` and reject
/// list/read results without `resultType`, `ttlMs` and `cacheScope`; legacy sessions (revision
/// negotiated through `initialize`) keep the old result shape.
#[test]
fn modern_clients_get_result_type() {
    let mut s = server();
    let meta = json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientInfo": {"name": "t", "version": "1"},
        "io.modelcontextprotocol/clientCapabilities": {},
    });
    for (id, method, params) in [
        (1, "tools/list", json!({"_meta": meta})),
        (2, "resources/list", json!({"_meta": meta})),
        (3, "resources/templates/list", json!({"_meta": meta})),
        (4, "resources/read", json!({"_meta": meta, "uri": "effectcraft://document"})),
        (5, "tools/call", json!({"_meta": meta, "name": "command_list", "arguments": {}})),
    ] {
        let r = rpc(&mut s, id, method, params);
        assert_eq!(r["resultType"], "complete", "{method}: {r}");
        if method != "tools/call" {
            assert!(r["ttlMs"].is_u64(), "{method}: {r}");
            assert!(matches!(r["cacheScope"].as_str(), Some("public" | "private")), "{method}: {r}");
        }
    }
    let mut s = server();
    rpc(&mut s, 1, "initialize", json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}}));
    for (id, method, params) in
        [(2, "tools/list", json!({})), (3, "resources/list", json!({})), (4, "resources/read", json!({"uri": "effectcraft://document"}))]
    {
        let r = rpc(&mut s, id, method, params);
        let res = r.as_object().unwrap();
        assert!(!res.contains_key("resultType") && !res.contains_key("ttlMs") && !res.contains_key("cacheScope"), "{method}: {r}");
    }
}

#[test]
fn render_job_state_recovers_a_poisoned_lock() {
    let shared = std::sync::Arc::new(effectcraft_engine::render_queue::JobShared::default());
    let worker = shared.clone();
    let _ = std::thread::spawn(move || {
        let mut state = worker.state.lock().unwrap();
        state.done = 3;
        panic!("synthetic worker panic while holding the progress lock");
    })
    .join();
    assert_eq!(shared.snapshot().done, 3);
}

/// A render that takes ~2 ms per frame and writes its file first (so a cancel leaves a partial
/// one to clean up).
struct SlowExporter {
    steps: u64,
    gate: Option<std::sync::Mutex<std::sync::mpsc::Receiver<()>>>,
}

impl effectcraft_engine::Exporter for SlowExporter {
    fn formats(&self) -> Vec<effectcraft_engine::project::render_queue::OutputFormat> {
        effectcraft_engine::project::render_queue::OutputFormat::ALL.to_vec()
    }
    fn export(&self, job: &effectcraft_engine::ExportJob, progress: &mut dyn FnMut(u64, u64) -> bool) -> Result<effectcraft_engine::ExportResult, String> {
        std::fs::write(job.path, b"partial").map_err(|e| e.to_string())?;
        let n = self.steps;
        for k in 0..=n {
            if !progress(k, n) {
                std::fs::remove_file(job.path).map_err(|e| e.to_string())?;
                return Err(effectcraft_engine::render_queue::CANCELLED.into());
            }
            match &self.gate {
                Some(gate) if k == 1 => {
                    let _ = gate.lock().unwrap().recv();
                }
                Some(_) => {}
                None => std::thread::sleep(std::time::Duration::from_millis(2)),
            }
        }
        Ok(effectcraft_engine::ExportResult { path: job.path.to_string(), frames: n, ..Default::default() })
    }
}

/// docs/mcp.md "Requests during a render": while a blocking render runs, every way of starting a
/// second render is refused (blocking, `wait: false`, inside a batch), and edits are applied to
/// the project without changing the running job, which renders the snapshot it started with.
#[test]
fn second_render_is_refused_and_edits_apply_during_a_render() {
    let dir = std::env::temp_dir().join(format!("effectcraft-mcp-busy-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (in_r, mut in_w) = std::io::pipe().unwrap();
    let (out_r, out_w) = std::io::pipe().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let server = std::thread::spawn(move || {
        let session = Session { exporter: Some(std::sync::Arc::new(SlowExporter { steps: 20, gate: Some(std::sync::Mutex::new(rx)) })), ..Default::default() };
        McpServer::new(Backend::headless(session)).serve(BufReader::new(in_r), out_w).unwrap();
    });
    let mut lines = BufReader::new(out_r).lines();
    let mut next = || -> Value { serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap() };
    let mut send = |v: Value| writeln!(in_w, "{v}").unwrap();
    let call =
        |id: u64, name: &str, arguments: Value| json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": name, "arguments": arguments}});
    send(json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18"}}));
    next();
    send(call(2, "command_run", json!({"id": "comp.new", "params": {"width": 64, "height": 64, "duration": 1}})));
    assert_eq!(next()["result"]["isError"], false);
    let a = dir.join("a.mp4").to_string_lossy().to_string();
    send(call(3, "command_run", json!({"id": "renderQueue.add", "params": {"output": a}})));
    assert_eq!(next()["result"]["isError"], false);
    send(call(4, "command_run", json!({"id": "renderQueue.render"})));
    send(call(5, "command_run", json!({"id": "renderQueue.render", "params": {"wait": false}})));
    send(call(6, "command_run", json!({"id": "renderQueue.render"})));
    send(call(7, "command_batch", json!({"steps": [{"id": "renderQueue.render", "params": {"wait": false}}]})));
    send(call(8, "command_run", json!({"id": "comp.new", "params": {"name": "Added while rendering", "width": 32, "height": 32, "duration": 1}})));
    let mut replies = std::collections::HashMap::new();
    while ![5, 6, 7, 8].into_iter().all(|id| replies.contains_key(&id)) {
        let m = next();
        replies.insert(m["id"].as_u64().unwrap(), m);
    }
    tx.send(()).unwrap();
    while !replies.contains_key(&4) {
        let m = next();
        replies.insert(m["id"].as_u64().unwrap(), m);
    }
    for id in [5, 6, 7] {
        let m = &replies[&id];
        assert_eq!(m["result"]["isError"], true, "a second render is refused: {m}");
        let text = m["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("already in progress") || text.contains("is rendering"), "{m}");
    }
    assert_eq!(replies[&8]["result"]["isError"], false, "edits are applied during a render");
    let done = &replies[&4];
    assert_eq!(done["result"]["isError"], false, "{done}");
    let v: Value = serde_json::from_str(done["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(v["items"].as_array().unwrap().len(), 1, "{v}");
    assert_eq!(v["items"][0]["statusLabel"], "Done", "{v}");
    send(call(9, "doc_inspect", json!({})));
    let doc = next();
    assert!(doc.to_string().contains("Added while rendering"), "{doc}");
    drop(in_w);
    server.join().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// docs/mcp.md "Progress and cancellation" over the stdio loop: a blocking `renderQueue.render`
/// reports `notifications/progress` for its token, other requests are answered while it renders,
/// and `notifications/cancelled` stops it, deletes the partial file and sends no response.
#[test]
fn render_progress_and_cancel() {
    let dir = std::env::temp_dir().join(format!("effectcraft-mcp-progress-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (in_r, mut in_w) = std::io::pipe().unwrap();
    let (out_r, out_w) = std::io::pipe().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let server = std::thread::spawn(move || {
        let session = Session { exporter: Some(std::sync::Arc::new(SlowExporter { steps: 20, gate: Some(std::sync::Mutex::new(rx)) })), ..Default::default() };
        McpServer::new(Backend::headless(session)).serve(BufReader::new(in_r), out_w).unwrap();
    });
    let mut lines = BufReader::new(out_r).lines();
    let mut next = || -> Value { serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap() };
    let mut send = |v: Value| writeln!(in_w, "{v}").unwrap();
    let run = |id: u64, cmd: &str, params: Value, token: Option<Value>| {
        let mut p = json!({"name": "command_run", "arguments": {"id": cmd, "params": params}});
        if let Some(t) = token {
            p["_meta"] = json!({"progressToken": t, "io.modelcontextprotocol/protocolVersion":"2026-07-28"});
        }
        json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": p})
    };
    send(json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18"}}));
    next();
    send(run(2, "comp.new", json!({"width": 64, "height": 64, "duration": 1}), None));
    assert_eq!(next()["result"]["isError"], false);
    let a = dir.join("a.mp4").to_string_lossy().to_string();
    send(run(3, "renderQueue.add", json!({"output": a}), None));
    assert_eq!(next()["result"]["isError"], false);
    send(run(4, "renderQueue.render", json!({}), Some(json!("tok"))));
    let (mut last, mut notes, mut asked, mut answered) = (-1.0, 0, false, false);
    let done = loop {
        let m = next();
        if m["method"] == "notifications/progress" {
            assert_eq!(m["params"]["progressToken"], "tok", "{m}");
            let p = m["params"]["progress"].as_f64().unwrap();
            assert!(p > last && p <= m["params"]["total"].as_f64().unwrap(), "{m}");
            (last, notes) = (p, notes + 1);
            if !asked && p > 0.0 {
                asked = true;
                send(json!({"jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": {"name": "doc_inspect", "arguments": {}}}));
            }
        } else if m["id"] == 5 {
            answered = true;
            assert_eq!(m["result"]["isError"], false, "{m}");
            tx.send(()).unwrap();
        } else {
            assert_eq!(m["id"], 4, "{m}");
            break m;
        }
    };
    assert_eq!(done["result"]["isError"], false, "{done}");
    assert_eq!(done["result"]["resultType"], "complete");
    assert_eq!(last, 1.0, "final progress reaches the total");
    let v: Value = serde_json::from_str(done["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(v["items"][0]["statusLabel"], "Done", "{v}");
    assert!(notes >= 2 && answered, "{notes} notifications; doc_inspect answered during the render: {answered}");
    let b = dir.join("b.mp4");
    send(run(6, "renderQueue.add", json!({"output": b.to_string_lossy()}), None));
    assert_eq!(next()["result"]["isError"], false);
    send(run(7, "renderQueue.render", json!({}), Some(json!(7))));
    loop {
        let m = next();
        assert_ne!(m["id"], 7, "{m}");
        if m["method"] == "notifications/progress" && m["params"]["progress"].as_f64().unwrap() > 0.0 {
            break;
        }
    }
    assert!(b.exists(), "the render started writing");
    send(json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 7, "reason": "test"}}));
    send(json!({"jsonrpc": "2.0", "id": 8, "method": "ping"}));
    let m = loop {
        let m = next();
        if m["method"] != "notifications/progress" {
            break m;
        }
    };
    assert_eq!(m["id"], 8, "no response for the cancelled request: {m}");
    tx.send(()).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    let v = loop {
        send(run(9, "renderQueue.list", json!({}), None));
        let v: Value = serde_json::from_str(next()["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        if v["rendering"] == false && v["items"][1]["statusLabel"] != "Rendering" {
            break v;
        }
        assert!(std::time::Instant::now() < deadline, "cancel did not stop the job: {v}");
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    assert!(!b.exists(), "partial output deleted");
    assert!(std::path::Path::new(&a).exists(), "completed earlier queue item is retained");
    assert_eq!(v["items"][1]["statusLabel"], "User Stopped", "{v}");
    drop(in_w);
    server.join().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn render_without_token_finishes_after_stdin_closes() {
    let dir = std::env::temp_dir().join(format!("ec-mcp-eof-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("complete.mp4");
    let mut s =
        McpServer::new(Backend::headless(Session { exporter: Some(std::sync::Arc::new(SlowExporter { steps: 2000, gate: None })), ..Default::default() }));
    let mut input = String::new();
    for (id, command, params) in
        [(1, "comp.new", json!({"width":16,"height":16})), (2, "renderQueue.add", json!({"output":path})), (3, "renderQueue.render", json!({}))]
    {
        input.push_str(&format!(
            "{}\n",
            json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":"command_run","arguments":{"id":command,"params":params}}})
        ));
    }
    let mut out = Vec::new();
    s.serve(std::io::Cursor::new(input), &mut out).unwrap();
    let replies: Vec<Value> = String::from_utf8(out).unwrap().lines().map(|line| serde_json::from_str(line).unwrap()).collect();
    assert_eq!(replies.len(), 3, "no token means no notifications: {replies:?}");
    assert_eq!(replies[2]["result"]["isError"], false);
    assert!(path.exists());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn panicked_render_worker_finishes_with_an_error() {
    struct BrokenExporter;
    impl effectcraft_engine::Exporter for BrokenExporter {
        fn formats(&self) -> Vec<effectcraft_engine::project::render_queue::OutputFormat> {
            effectcraft_engine::project::render_queue::OutputFormat::ALL.to_vec()
        }
        fn export(&self, _: &effectcraft_engine::ExportJob, _: &mut dyn FnMut(u64, u64) -> bool) -> Result<effectcraft_engine::ExportResult, String> {
            panic!("synthetic exporter failure");
        }
    }
    let mut session = Session { exporter: Some(std::sync::Arc::new(BrokenExporter)), ..Default::default() };
    session.execute("comp.new", json!({"width":16,"height":16})).unwrap();
    session.execute("renderQueue.add", json!({"output":"unused.mp4"})).unwrap();
    session.execute("renderQueue.render", json!({"wait":false})).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while session.is_rendering() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(!session.is_rendering(), "a panicked worker must not leave an unfinishable job");
    session.poll_render();
    let queue = session.execute("renderQueue.list", json!({})).unwrap();
    assert!(queue.to_string().contains("synthetic exporter failure"), "{queue}");
    session.execute("renderQueue.add", json!({"output":"unused-again.mp4"})).unwrap();
    let mut server = McpServer::new(Backend::headless(session));
    let input =
        json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"command_run","arguments":{"id":"renderQueue.render"}}}).to_string() + "\n";
    let mut out = Vec::new();
    server.serve(std::io::Cursor::new(input), &mut out).unwrap();
    let reply: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(reply["result"]["isError"], true, "{reply}");
}

#[test]
fn command_tools_accept_id_as_an_alias() {
    let mut s = server();
    let (_, err) = call(&mut s, "execute_command", json!({}));
    assert!(err, "neither key is an error");
}

/// A link re-pointed after a save was allowed doesn't take it out of the write roots (#2873). The
/// session here has the confined services and no check of its commands, which is what a save meets
/// when the link changed after that check.
#[cfg(unix)]
#[test]
fn a_save_checks_the_write_roots_where_its_links_lead_when_it_writes() {
    use crate::confine::{ConfinedServices, Confinement};
    use std::os::unix::fs::symlink;
    let base = std::env::temp_dir().join(format!("ec-mcp-save-link-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let (write, outside) = (base.join("out"), base.join("elsewhere"));
    std::fs::create_dir_all(write.join("links")).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    let (inside, other) = (write.join("real.ecproj"), outside.join("other.ecproj"));
    std::fs::write(&inside, b"before").unwrap();
    std::fs::write(&other, b"before").unwrap();
    symlink("../real.ecproj", write.join("links/inside.ecproj")).unwrap();
    symlink(&other, write.join("links/file.ecproj")).unwrap();
    symlink(&outside, write.join("links/folder")).unwrap();
    let mut s = effectcraft_engine::Session::default();
    s.services = std::sync::Arc::new(ConfinedServices::new(s.services.clone(), Confinement::new(&[], std::slice::from_ref(&write)).unwrap()));
    let mut save = |link: &str| s.execute("file.saveAs", json!({"path": write.join("links").join(link).to_string_lossy()}));
    for link in ["file.ecproj", "folder/other.ecproj", "folder/new.ecproj"] {
        let e = save(link).expect_err(link).to_string();
        assert!(e.contains("outside the automation roots"), "{link}: {e}");
    }
    assert_eq!(std::fs::read(&other).unwrap(), b"before", "the save left the write root");
    assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 1, "nothing was written outside");
    // a link that stays inside is followed, through `..` too
    save("inside.ecproj").unwrap();
    assert_ne!(std::fs::read(&inside).unwrap(), b"before");
    // The entry a project write replaces is what is judged, not where a link at that entry leads:
    // a link outside the roots that leads inside them is refused, and one inside that leads
    // outside is replaced, leaving its target alone.
    let saved = std::fs::read(&inside).unwrap();
    let (outward, inward) = (outside.join("to-inside.ecproj"), write.join("to-outside.ecproj"));
    symlink(&inside, &outward).unwrap();
    symlink(&other, &inward).unwrap();
    let e = s.services.write_project(&outward.to_string_lossy(), b"after").expect_err("the entry is outside the write roots");
    assert!(e.to_string().contains("outside the automation roots"), "{e}");
    assert_eq!(std::fs::read(&inside).unwrap(), saved);
    assert!(std::fs::symlink_metadata(&outward).unwrap().file_type().is_symlink(), "the link outside was replaced");
    s.services.write_project(&inward.to_string_lossy(), b"after").unwrap();
    assert_eq!(std::fs::read(&inward).unwrap(), b"after");
    assert!(!std::fs::symlink_metadata(&inward).unwrap().file_type().is_symlink());
    assert_eq!(std::fs::read(&other).unwrap(), b"before");
    let _ = std::fs::remove_dir_all(&base);
}

/// #500: `--automation-read-root` / `--automation-write-root` confine the files an agent reads
/// and writes: inside the roots works, outside (or relative, `..`, through a symbolic link, by
/// a batch step, by Save to the project's own file, from a script) is refused.
#[test]
fn automation_roots_confine_file_access() {
    use crate::confine::Confinement;
    let base = std::env::temp_dir().join(format!("ec-mcp-confine-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let (read, write, outside) = (base.join("in"), base.join("out"), base.join("elsewhere"));
    for d in [&read, &write, &outside] {
        std::fs::create_dir_all(d).unwrap();
    }
    let p = |d: &std::path::Path, f: &str| d.join(f).to_string_lossy().into_owned();
    // Unconfined (the default): anywhere.
    let mut s = server();
    call_json(&mut s, "execute_command", json!({"command": "comp.new", "params": {"name": "A", "width": 64, "height": 64}}));
    call_json(&mut s, "save_project", json!({"path": p(&outside, "free.ecproj")}));
    call_json(&mut s, "save_project", json!({"path": p(&read, "source.ecproj")}));

    let mut s = server();
    s.backend().confine(Confinement::new(std::slice::from_ref(&read), std::slice::from_ref(&write)).unwrap());
    let denied = |s: &mut McpServer, name: &str, args: Value| {
        let (c, err) = call(s, name, args.clone());
        assert!(err, "{name} {args} should be refused: {c:?}");
        c[0]["text"].as_str().unwrap_or_default().to_string()
    };
    // #2479: an unsaved project's queue item without `output` would write to the home folder.
    call_json(&mut s, "execute_command", json!({"command": "comp.new", "params": {"name": "Unsaved", "width": 64, "height": 64}}));
    let msg = denied(&mut s, "execute_command", json!({"command": "renderQueue.add", "params": {"comp": "Unsaved"}}));
    assert!(msg.contains("home folder") && msg.contains("give `output`"), "{msg}");
    call_json(&mut s, "execute_command", json!({"command": "renderQueue.add", "params": {"comp": "Unsaved", "output": p(&write, "unsaved.mp4")}}));
    call_json(&mut s, "execute_command", json!({"command": "renderQueue.remove"}));
    // Reading: inside a read root, not outside.
    call_json(&mut s, "open_project", json!({"path": p(&read, "source.ecproj")}));
    let msg = denied(&mut s, "open_project", json!({"path": p(&outside, "free.ecproj")}));
    assert!(msg.contains("outside the automation roots"), "{msg}");
    // Writing: inside a write root only; not into a read root, not relative, not with `..`.
    call_json(&mut s, "save_project", json!({"path": p(&write, "saved.ecproj")}));
    assert!(write.join("saved.ecproj").is_file());
    denied(&mut s, "save_project", json!({"path": p(&read, "copy.ecproj")}));
    denied(&mut s, "save_project", json!({"path": "relative.ecproj"}));
    denied(&mut s, "save_project", json!({"path": p(&write, "../elsewhere/up.ecproj")}));
    denied(&mut s, "execute_command", json!({"command": "comp.saveFrameAs", "params": {"path": p(&outside, "f.png")}}));
    // Any other absolute path a command is given.
    denied(&mut s, "execute_command", json!({"command": "renderQueue.add", "params": {"output": p(&outside, "movie.mp4")}}));
    // A batch step.
    let steps = json!([{"command": "comp.new", "params": {"name": "B"}}, {"command": "file.saveAs", "params": {"path": p(&outside, "b.ecproj")}}]);
    denied(&mut s, "batch", json!({"steps": steps}));
    let steps = json!([{"command": "file.saveAs", "params": {"path": "$1.path"}}]);
    denied(&mut s, "batch", json!({"steps": steps}));
    // Save (and Increment and Save) write the open project's own file: it must be writable.
    call_json(&mut s, "open_project", json!({"path": p(&read, "source.ecproj")}));
    denied(&mut s, "save_project", json!({}));
    denied(&mut s, "execute_command", json!({"command": "file.incrementAndSave"}));
    // Rendering the queue writes its items' outputs (by default beside the project).
    call_json(&mut s, "execute_command", json!({"command": "renderQueue.add", "params": {"comp": "A"}}));
    let queue = call_json(&mut s, "execute_command", json!({"command": "renderQueue.list"}));
    assert!(queue["items"][0]["outputPath"].as_str().is_some_and(|o| o.starts_with(&*read.to_string_lossy())), "{queue}");
    let msg = denied(&mut s, "execute_command", json!({"command": "renderQueue.render"}));
    assert!(msg.contains("cannot write"), "{msg}");
    call_json(&mut s, "open_project", json!({"path": p(&write, "saved.ecproj")}));
    call_json(&mut s, "save_project", json!({}));
    // Through a symbolic link out of a root.
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&outside, write.join("link")).unwrap();
        denied(&mut s, "save_project", json!({"path": p(&write.join("link"), "escaped.ecproj")}));
        assert!(!outside.join("escaped.ecproj").exists());
        // A project save follows a link to its file (#2873), so a link inside the write root
        // to a file outside it is refused as that file would be, and the file is as it was.
        let free = std::fs::read(outside.join("free.ecproj")).unwrap();
        std::os::unix::fs::symlink(outside.join("free.ecproj"), write.join("alias.ecproj")).unwrap();
        denied(&mut s, "save_project", json!({"path": p(&write, "alias.ecproj")}));
        assert_eq!(std::fs::read(outside.join("free.ecproj")).unwrap(), free, "the save wrote through the link");
        // A link to a file that doesn't exist yet is refused too: the save would create it outside.
        std::os::unix::fs::symlink(outside.join("ghost.ecproj"), write.join("ghost.ecproj")).unwrap();
        denied(&mut s, "save_project", json!({"path": p(&write, "ghost.ecproj")}));
        assert!(!outside.join("ghost.ecproj").exists(), "the save created the link's target outside the roots");
        assert!(std::fs::symlink_metadata(write.join("ghost.ecproj")).unwrap().file_type().is_symlink());
    }
    // Scripts can read and write anything: refused.
    denied(&mut s, "run_script", json!({"code": "1 + 1"}));
    denied(&mut s, "execute_command", json!({"command": "file.runScript", "params": {"path": p(&read, "x.jsx")}}));
    // So can Plug-in Library jobs: they download modules, install code that loads at start-up and read `file://` catalogs.
    for c in ["library.refresh", "library.install", "library.update", "library.uninstall", "library.loadInstalled", "library.preview"] {
        let msg = denied(&mut s, "execute_command", json!({"command": c, "params": {"id": "x"}}));
        assert!(msg.contains("not available while file access is confined"), "{msg}");
    }
    let steps = json!([{"command": "library.install", "params": {"id": "x"}}]);
    denied(&mut s, "batch", json!({"steps": steps}));
    call_json(&mut s, "execute_command", json!({"command": "library.list"}));
    // Effect helpers are native programs: starting them or loading through them is refused too.
    denied(&mut s, "execute_command", json!({"command": "effect.helpers.scan"}));
    denied(&mut s, "execute_command", json!({"command": "effect.helpers.load", "params": {"path": p(&read, "x.ofx")}}));
    for (id, params) in [
        ("file.runStartupScripts", json!({})),
        ("file.runShutdownScripts", json!({})),
        // ScriptUI panels run their script when they open.
        ("window.scriptPanel", json!({"name": "Layer Tools.jsx"})),
        ("window.restoreScriptPanels", json!({})),
    ] {
        let msg = denied(&mut s, "execute_command", json!({"command": id, "params": params}));
        assert!(msg.contains("not available while file access is confined"), "{id}: {msg}");
        let msg = denied(&mut s, "batch", json!({"steps": [{"command": id, "params": params}]}));
        assert!(msg.contains("not available while file access is confined"), "{id}: {msg}");
    }
    // Writes to the files the agent named: none outside.
    assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 1, "only the unconfined save");
    let _ = std::fs::remove_dir_all(&base);
}

/// #2479: a queued output the agent didn't name is derived from where the project sits, so on a
/// project that has never been saved it lands in the home folder, outside every automation root.
/// Queueing it there is refused, rather than leaving an item that can never be rendered.
#[test]
fn automation_roots_refuse_a_queued_output_from_an_unsaved_project() {
    use crate::confine::Confinement;
    let base = std::env::temp_dir().join(format!("ec-mcp-default-out-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let write = base.join("out");
    std::fs::create_dir_all(&write).unwrap();
    let p = |f: &str| write.join(f).to_string_lossy().into_owned();
    let mut s = server();
    s.backend().confine(Confinement::new(&[], std::slice::from_ref(&write)).unwrap());
    call_json(&mut s, "execute_command", json!({"command": "comp.new", "params": {"name": "A", "width": 64, "height": 64}}));
    // Never saved: neither way of queueing a render may fall back to the home folder.
    for command in ["renderQueue.add", "render.preRender", "file.createProxy"] {
        let (c, err) = call(&mut s, "execute_command", json!({"command": command, "params": {"comp": "A"}}));
        assert!(err, "`{command}` without an output should be refused: {c:?}");
        let msg = c[0]["text"].as_str().unwrap_or_default();
        assert!(msg.contains("the project has no file yet"), "`{command}`: {msg}");
    }
    // An array where a path goes: the engine reads a scalar, so this is no output either.
    let (c, err) = call(&mut s, "execute_command", json!({"command": "file.createProxy", "params": {"comp": "A", "path": [p("arr.mov")]}}));
    assert!(err, "an array where the output goes should be refused: {c:?}");
    assert!(c[0]["text"].as_str().unwrap_or_default().contains("the project has no file yet"), "{c:?}");
    // Naming an Output Module template instead of a file is the same: its own output is relative.
    let (c, err) = call(&mut s, "execute_command", json!({"command": "render.preRender", "params": {"comp": "A", "output": "Lossless"}}));
    assert!(err, "a template output should be refused too: {c:?}");
    assert!(c[0]["text"].as_str().unwrap_or_default().contains("the project has no file yet"), "{c:?}");
    let queue = call_json(&mut s, "execute_command", json!({"command": "renderQueue.list"}));
    assert_eq!(queue["items"].as_array().map(Vec::len), Some(0), "nothing was queued: {queue}");
    // Naming an output inside a write root is how it is done.
    call_json(&mut s, "execute_command", json!({"command": "renderQueue.add", "params": {"comp": "A", "output": p("named.mp4")}}));
    // A proxy named outside the roots is refused. Whether that reads as a write or a read is
    // #1347's to classify, so this asserts the refusal and not its wording. The path is a sibling
    // of the write root rather than `/elsewhere/…`, which is not absolute on Windows and would be
    // refused for that instead.
    let outside = base.join("elsewhere").join("proxy.mov").to_string_lossy().into_owned();
    let (c, err) = call(&mut s, "execute_command", json!({"command": "file.createProxy", "params": {"comp": "A", "path": outside}}));
    assert!(err, "a proxy outside the roots should be refused: {c:?}");
    assert!(c[0]["text"].as_str().unwrap_or_default().contains("outside the automation roots"), "{c:?}");
    // Once the project is saved there, the default output (beside it) is queued as before.
    call_json(&mut s, "save_project", json!({"path": p("proj.ecproj")}));
    // A name that is not a path is an Output Module template, and the output it resolves to lands
    // beside the saved project: inside the write root, so it is allowed (#1347 relies on this).
    call_json(&mut s, "execute_command", json!({"command": "file.createProxy", "params": {"comp": "A", "path": "ProxyTemplate"}}));
    call_json(&mut s, "execute_command", json!({"command": "renderQueue.add", "params": {"comp": "A"}}));
    let queue = call_json(&mut s, "execute_command", json!({"command": "renderQueue.list"}));
    let out = queue["items"][1]["outputPath"].as_str().unwrap_or_default();
    assert!(out.starts_with(&*write.to_string_lossy()), "{queue}");
    let _ = std::fs::remove_dir_all(&base);
}

/// #2131 (audit F-11, "Running code"): `script.run` and the Scripts menu are refused while file
/// access is confined, but a ScriptUI panel's script runs just as freely — when the panel opens,
/// when an event reaches one of its controls, or when one of its tasks comes due — and
/// `prefs.set` could grant every script run afterwards the file and network access the user
/// withheld, in the settings file, long after the session. All of that is refused too.
#[test]
fn automation_roots_refuse_running_script_code() {
    use crate::confine::Confinement;
    let base = std::env::temp_dir().join(format!("ec-mcp-scripts-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    let mut s = server();
    s.backend().confine(Confinement::new(&[], std::slice::from_ref(&base)).unwrap());
    let refused = |s: &mut McpServer, name: &str, args: Value| {
        let (c, err) = call(s, name, args.clone());
        assert!(err, "{name} {args} should be refused: {c:?}");
        c[0]["text"].as_str().unwrap_or_default().to_string()
    };
    // Every way a script's code starts.
    for (command, params) in [
        ("window.scriptPanel", json!({"name": "Layer Tools.jsx"})),
        ("window.restoreScriptPanels", json!({})),
        ("script.runTasks", json!({})),
        ("scriptui.click", json!({"window": 1, "widget": 2})),
        ("scriptui.set", json!({"window": 1, "widget": 2, "value": 1})),
        ("scriptui.mouse", json!({"window": 1, "widget": 2, "type": "click"})),
        ("scriptui.close", json!({"window": 1})),
        ("scriptui.fileDialog", json!({"host": 1, "paths": null})),
    ] {
        let msg = refused(&mut s, "execute_command", json!({"command": command, "params": params}));
        assert!(msg.contains("not available while file access is confined"), "`{command}`: {msg}");
    }
    // Including as a batch step.
    let msg = refused(&mut s, "batch", json!({"steps": [{"command": "window.scriptPanel", "params": {"name": "x.jsx"}}]}));
    assert!(msg.contains("not available while file access is confined"), "{msg}");
    // What scripts may do stays as the user left it, by either spelling of the setting.
    for params in [
        json!({"key": "scripting.allowScriptsWriteFiles", "value": true}),
        json!({"key": "scripting.allow_scripts_write_files", "value": true}),
        json!({"values": {"scripting.warnExecutingFiles": false}}),
        json!({"values": {"general.showToolTips": false, "scripting.enableJsDebugger": true}}),
        // `Prefs::set` makes a JSON pointer of the key, so this spelling resolves too…
        json!({"key": "scripting/allowScriptsWriteFiles", "value": true}),
        // …and the page on its own replaces every setting on it.
        json!({"key": "scripting", "value": {"allowScriptsWriteFiles": true}}),
        json!({"values": {"scripting": {"warnExecutingFiles": false}}}),
    ] {
        let msg = refused(&mut s, "execute_command", json!({"command": "prefs.set", "params": params}));
        assert!(msg.contains("what a script may do"), "{msg}");
    }
    let got = call_json(&mut s, "execute_command", json!({"command": "prefs.get", "params": {"key": "scripting.allowScriptsWriteFiles"}}));
    assert_eq!(got, json!(false), "{got}");
    // Other settings, and looking at the script windows, still work.
    call_json(&mut s, "execute_command", json!({"command": "prefs.set", "params": {"key": "general.showToolTips", "value": false}}));
    call_json(&mut s, "execute_command", json!({"command": "scriptui.list"}));
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn blender_export_requires_an_absolute_path_in_a_write_root() {
    use crate::confine::Confinement;
    let base = std::env::temp_dir().join(format!("ec-blender-confine-{}", std::process::id()));
    let (read, write) = (base.join("read"), base.join("write"));
    for dir in [&read, &write] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let confinement = Confinement::new(std::slice::from_ref(&read), std::slice::from_ref(&write)).unwrap();
    let check = |path: &std::path::Path| confinement.check_command("camera.exportBlender", &json!({"path": path}));
    assert!(check(&write.join("scene.py")).unwrap().is_empty());
    for path in [read.join("scene.py"), base.join("outside.py"), write.join("../read/scene.py")] {
        assert!(check(&path).is_err(), "must deny {}", path.display());
    }
    for path in ["scene.py", "./scene.py", "write/scene.py", "../scene.py"] {
        let error = check(std::path::Path::new(path)).unwrap_err().to_string();
        assert!(error.contains("give an absolute path"), "{path}: {error}");
    }
    let read_only = Confinement::new(std::slice::from_ref(&write), &[]).unwrap();
    assert!(read_only.check_command("camera.exportBlender", &json!({"path": write.join("scene.py")})).is_err());
    for path in [json!(read.join("scene.py")), json!("scene.py"), json!("$1.path")] {
        let batch = json!({"steps": [{"command": "camera.exportBlender", "params": {"path": path}}]});
        assert!(confinement.check_command("engine.batch", &batch).is_err());
    }
    std::fs::remove_dir_all(&base).unwrap();
}

/// #1227: importing a template extracts its media into `<name> Media` next to it, so with file
/// access confined that folder must be inside a write root; a template without media only needs
/// to be readable.
#[test]
fn a_confined_template_import_writes_its_media_only_inside_a_write_root() {
    use crate::confine::Confinement;
    use effectcraft_engine::project::{Footage, FootageKind, ItemKind, LayerSource, build};
    let base = std::env::temp_dir().join(format!("ec-mcp-template-media-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let (read, write) = (base.join("in"), base.join("out"));
    for d in [&read, &write] {
        std::fs::create_dir_all(d).unwrap();
    }
    let p = |d: &std::path::Path, f: &str| d.join(f).to_string_lossy().into_owned();
    // Two templates in the read root: one carrying a picture, one with nothing to extract.
    image::RgbaImage::from_pixel(4, 4, image::Rgba([255, 0, 0, 255])).save(read.join("pic.png")).unwrap();
    let mut s = Session::default();
    s.execute("comp.new", json!({"name": "WithMedia", "width": 16, "height": 16, "frameRate": 30, "duration": 1})).unwrap();
    let with_media = s.active_comp_id().unwrap();
    {
        let proj = std::sync::Arc::make_mut(&mut s.project);
        let foot = Footage { path: p(&read, "pic.png"), kind: FootageKind::Still, width: 4, height: 4, has_video: true, ..Default::default() };
        let item = proj.add_item("pic.png", Default::default(), None, ItemKind::Footage(foot));
        let comp = proj.comp(with_media).unwrap().clone();
        let layer = build::layer(proj, &comp, "pic.png", LayerSource::Footage { item }, (4, 4), None);
        let ItemKind::Comp(c) = &mut proj.item_mut(with_media).unwrap().kind else { panic!("comp") };
        std::sync::Arc::make_mut(c).layers.push(layer);
    }
    // A template needs an Essential Graphics control.
    let pic = s.project.comp(with_media).unwrap().layers[0].id.0;
    s.execute("essential.addProperty", json!({"layer": pic, "path": "transform/opacity"})).unwrap();
    s.execute("comp.new", json!({"name": "Plain", "width": 16, "height": 16, "frameRate": 30, "duration": 1})).unwrap();
    let plain = s.active_comp_id().unwrap();
    let solid = s.execute("layer.newSolid", json!({"color": "#ffffff"})).unwrap()["layer"].as_u64().unwrap();
    s.execute("essential.addProperty", json!({"layer": solid, "path": "transform/opacity"})).unwrap();
    s.execute("essential.exportTemplate", json!({"comp": with_media.0, "path": p(&read, "media.ectemplate")})).unwrap();
    s.execute("essential.exportTemplate", json!({"comp": plain.0, "path": p(&read, "plain.ectemplate")})).unwrap();
    let info = s.execute("essential.templateInfo", json!({"path": p(&read, "media.ectemplate")})).unwrap();
    assert_eq!(info["mediaFiles"], 1, "{info}");
    assert_eq!(info["mediaFolder"], p(&read, "media Media"));

    // The decision comes from the template file, never from the app's reply: an older app
    // answers with the template's own manifest, so its author could write any `mediaFiles` and
    // `mediaFolder` (a write root's folder, or no media at all).
    {
        use crate::confine::Lookup;
        let c = Confinement::new(std::slice::from_ref(&read), std::slice::from_ref(&write)).unwrap();
        let forged = json!({"mediaFiles": 0, "mediaFolder": p(&write, "media Media")});
        let media = Lookup::TemplateMedia(p(&read, "media.ectemplate"));
        assert!(c.check_lookup(&media, &forged).is_err(), "a template with media in a read-only root is refused whatever the reply says");
        assert!(c.check_lookup(&media, &json!({})).is_err());
        let plain = Lookup::TemplateMedia(p(&read, "plain.ectemplate"));
        let outside = json!({"mediaFiles": 1, "mediaFolder": p(&base, "nowhere")});
        assert!(c.check_lookup(&plain, &outside).is_ok(), "a template with no media needs only to be readable");
        let gone = Lookup::TemplateMedia(p(&read, "missing.ectemplate"));
        assert!(c.check_lookup(&gone, &forged).is_err(), "a template that can't be read is refused");
    }

    let mut s = McpServer::new(Backend::headless(Session::default()));
    s.backend().confine(Confinement::new(std::slice::from_ref(&read), std::slice::from_ref(&write)).unwrap());
    call_json(&mut s, "execute_command", json!({"command": "comp.new", "params": {"name": "Show", "width": 16, "height": 16}}));
    // Media into a read-only root: refused, and nothing is extracted.
    let (c, err) = call(&mut s, "execute_command", json!({"command": "essential.importTemplate", "params": {"path": p(&read, "media.ectemplate")}}));
    assert!(err, "{c:?}");
    assert!(c[0]["text"].as_str().unwrap_or_default().contains("cannot write"), "{c:?}");
    assert!(!read.join("media Media").exists());
    // In a batch it can't be checked step by step: refused too.
    let (_, err) = call(&mut s, "batch", json!({"steps": [{"command": "essential.importTemplate", "params": {"path": p(&read, "media.ectemplate")}}]}));
    assert!(err);
    assert!(!read.join("media Media").exists());
    // No media: reading is enough.
    call_json(&mut s, "execute_command", json!({"command": "essential.importTemplate", "params": {"path": p(&read, "plain.ectemplate")}}));
    // The same template in a write root extracts its media there.
    std::fs::copy(read.join("media.ectemplate"), write.join("media.ectemplate")).unwrap();
    call_json(&mut s, "execute_command", json!({"command": "essential.importTemplate", "params": {"path": p(&write, "media.ectemplate")}}));
    assert!(write.join("media Media").is_dir());
    let _ = std::fs::remove_dir_all(&base);
}

/// `render_frame` writes the frame to the `path` it is given, and never over a file the open
/// project reads (#1743): footage, a proxy or the project file. The refusal comes before the
/// frame is rendered, and the file is untouched.
#[test]
fn render_frame_never_writes_over_a_file_the_project_reads() {
    use effectcraft_engine::{
        color::Label,
        project::{Footage, FootageKind, ItemKind},
    };
    use std::sync::Arc;
    let dir = std::env::temp_dir().join(format!("effectcraft-mcp-overwrite-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let (clip, project) = (dir.join("clip.png"), dir.join("Project.ecproj"));
    std::fs::write(&clip, b"SOURCE FOOTAGE").unwrap();
    let mut session = Session::default();
    session.execute("comp.new", json!({"width": 16, "height": 16})).unwrap();
    session.execute("file.saveAs", json!({"path": project.to_string_lossy()})).unwrap();
    Arc::make_mut(&mut session.project).add_item(
        "clip.png",
        Label::Aqua,
        None,
        ItemKind::Footage(Footage {
            path: clip.to_string_lossy().into_owned(),
            kind: FootageKind::Still,
            width: 16,
            height: 16,
            has_video: true,
            ..Default::default()
        }),
    );
    let saved = std::fs::read(&project).unwrap();
    let mut s = McpServer::new(Backend::headless(session));
    for (file, what) in [(&clip, "footage"), (&project, "project")] {
        let (c, err) = call(&mut s, "render_frame", json!({"path": file.to_string_lossy(), "inline": false}));
        let text = c[0]["text"].as_str().unwrap();
        assert!(err && text.contains(&*file.to_string_lossy()) && text.contains(what), "{what}: {text}");
    }
    assert_eq!(std::fs::read(&clip).unwrap(), b"SOURCE FOOTAGE", "the footage is as it was");
    assert_eq!(std::fs::read(&project).unwrap(), saved, "the project file is as it was");
    // Anywhere else it writes the PNG.
    let free = dir.join("frame.png");
    let (c, err) = call(&mut s, "render_frame", json!({"path": free.to_string_lossy(), "inline": false}));
    assert!(!err, "{c:?}");
    assert_eq!(&std::fs::read(&free).unwrap()[..8], b"\x89PNG\r\n\x1a\n");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The same through the desktop app: the app knows the project's files, so the tool asks it
/// (`file.checkOutput`) before it writes anything.
#[test]
fn bridged_render_frame_asks_the_app_before_it_writes() {
    use effectcraft_engine::project::{Footage, FootageKind};
    struct Probe;
    impl effectcraft_engine::Importer for Probe {
        fn probe(&self, path: &str) -> Result<Footage, String> {
            Ok(Footage { path: path.to_string(), kind: FootageKind::Still, width: 4, height: 4, has_video: true, ..Default::default() })
        }
    }
    let dir = std::env::temp_dir().join(format!("effectcraft-mcp-bridge-overwrite-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let clip = dir.join("clip.png");
    std::fs::write(&clip, b"SOURCE FOOTAGE").unwrap();

    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        let (stream, _) = l.accept().unwrap();
        let mut out = stream.try_clone().unwrap();
        let mut session = Session { importer: Some(std::sync::Arc::new(Probe)), ..Default::default() };
        for line in BufReader::new(stream).lines() {
            let msg: Value = serde_json::from_str(&line.unwrap()).unwrap();
            let p = &msg["params"];
            let mut reply = match msg["method"].as_str().unwrap() {
                "engine.execute" => match session.execute(p["command"].as_str().unwrap(), p["params"].clone()) {
                    Ok(v) => json!({"ok": true, "result": v}),
                    Err(e) => json!({"ok": false, "error": e.to_string()}),
                },
                "render.frame" if p["write"] == true && p["path"].is_string() => fake_render_frame(&session, p),
                "render.frame" => json!({"ok": false, "error": "a frame save must be one app-owned write"}),
                m => json!({"ok": false, "error": format!("unknown method `{m}`")}),
            };
            reply["id"] = msg["id"].clone();
            writeln!(out, "{reply}").unwrap();
        }
    });
    let mut s = McpServer::new(Backend::bridge(&port.to_string(), crate::SignIn::None).unwrap());
    call_json(&mut s, "execute_command", json!({"command": "comp.new", "params": {"width": 16, "height": 16}}));
    call_json(&mut s, "execute_command", json!({"command": "file.import", "params": {"paths": [clip.to_string_lossy()]}}));

    let (c, err) = call(&mut s, "render_frame", json!({"path": clip.to_string_lossy(), "inline": false}));
    let text = c[0]["text"].as_str().unwrap();
    assert!(err && text.contains("clip.png") && text.contains("footage"), "{text}");
    assert_eq!(std::fs::read(&clip).unwrap(), b"SOURCE FOOTAGE", "the footage is as it was");
    // Anywhere else it writes the PNG.
    let free = dir.join("frame.png");
    let (c, err) = call(&mut s, "render_frame", json!({"path": free.to_string_lossy(), "inline": false}));
    assert!(!err, "{c:?}");
    assert_eq!(&std::fs::read(&free).unwrap()[..8], b"\x89PNG\r\n\x1a\n");
    let _ = std::fs::remove_dir_all(&dir);
}

/// #2131 F-11 ("Indirect reads"): a project opened or imported from inside a read root names its
/// footage, and those files are read when it renders. Footage outside the roots (an absolute
/// path, `../`, a symbolic link to a file or a folder out of the root) must not reach the agent:
/// its layer renders as missing footage, while footage inside the roots still renders.
#[test]
fn automation_roots_confine_the_footage_a_project_names() {
    use crate::confine::Confinement;
    let base = std::env::temp_dir().join(format!("ec-mcp-footage-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let (read, write, outside) = (base.join("in"), base.join("out"), base.join("elsewhere"));
    for d in [&read, &write, &outside] {
        std::fs::create_dir_all(d).unwrap();
    }
    let red = image::RgbaImage::from_pixel(8, 8, image::Rgba([255, 0, 0, 255]));
    red.save(outside.join("secret.png")).unwrap();
    red.save(read.join("own.png")).unwrap();
    let p = |d: &std::path::Path, f: &str| d.join(f).to_string_lossy().into_owned();
    // A project in the read root showing `footage`, saved unconfined.
    let project = |name: &str, footage: &str| {
        let mut s = McpServer::new(Backend::headless(effectcraft_host::session()));
        call_json(&mut s, "execute_command", json!({"command": "comp.new", "params": {"name": "C", "width": 8, "height": 8}}));
        let imported = call_json(&mut s, "execute_command", json!({"command": "file.import", "params": {"paths": [footage]}}));
        let item = imported["items"][0].as_u64().or_else(|| imported["item"].as_u64()).unwrap_or_else(|| panic!("{imported}"));
        call_json(&mut s, "execute_command", json!({"command": "layer.addItem", "params": {"comp": "C", "item": item}}));
        let path = p(&read, name);
        call_json(&mut s, "save_project", json!({"path": path}));
        path
    };
    // The middle pixel of comp C: red when the footage was read.
    let shows_red = |s: &mut McpServer| {
        let (c, err) = call(s, "render_frame", json!({"comp": "C"}));
        assert!(!err, "{c:?}");
        let png = base64::decode(c[0]["data"].as_str().unwrap()).unwrap();
        let px = image::load_from_memory(&png).unwrap().to_rgba8().get_pixel(4, 4).0;
        px[0] > 200 && px[3] > 200
    };
    let mut projects = vec![("absolute", project("absolute.ecproj", &p(&outside, "secret.png")))];
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(outside.join("secret.png"), read.join("link.png")).unwrap();
        std::os::unix::fs::symlink(&outside, read.join("dir")).unwrap();
        projects.push(("linked file", project("linked-file.ecproj", &p(&read, "link.png"))));
        projects.push(("linked folder", project("linked-folder.ecproj", &p(&read.join("dir"), "secret.png"))));
    }
    // Relative to the project: `../elsewhere/secret.png`, written into a copy of a project.
    let own = project("own.ecproj", &p(&read, "own.png"));
    let text = std::fs::read_to_string(&own).unwrap();
    assert!(text.contains(&p(&read, "own.png")) || text.contains("own.png"), "{text}");
    let relative = text.replace(&p(&read, "own.png"), "../elsewhere/secret.png").replace("\"own.png\"", "\"../elsewhere/secret.png\"");
    std::fs::write(read.join("relative.ecproj"), relative).unwrap();
    projects.push(("relative", p(&read, "relative.ecproj")));

    let confined = || {
        let mut s = McpServer::new(Backend::headless(effectcraft_host::session()));
        s.backend().confine(Confinement::new(std::slice::from_ref(&read), std::slice::from_ref(&write)).unwrap());
        s
    };
    // Footage inside the read root renders.
    let mut s = confined();
    call_json(&mut s, "open_project", json!({"path": own}));
    assert!(shows_red(&mut s), "footage inside the read root");
    for (how, path) in &projects {
        // Unconfined, the project shows the outside file.
        let mut s = McpServer::new(Backend::headless(effectcraft_host::session()));
        call_json(&mut s, "open_project", json!({"path": path}));
        assert!(shows_red(&mut s), "{how}: unconfined shows the footage");
        // Confined: opened, or imported into the open project.
        let mut s = confined();
        call_json(&mut s, "open_project", json!({"path": path}));
        assert!(!shows_red(&mut s), "{how}: opened, the footage outside the roots was read");
        let mut s = confined();
        call_json(&mut s, "execute_command", json!({"command": "file.importProject", "params": {"path": path}}));
        assert!(!shows_red(&mut s), "{how}: imported, the footage outside the roots was read");
    }
    let _ = std::fs::remove_dir_all(&base);
}

/// A folder inside the read root listing links to files outside it: an imported sequence takes
/// only the links that resolve inside the roots, so the file a link points to outside is never
/// probed (its size and codec would end up in the imported item).
#[test]
fn automation_roots_leave_out_the_links_to_files_outside_when_importing_a_folder() {
    #[cfg(unix)]
    {
        use crate::confine::Confinement;
        let base = std::env::temp_dir().join(format!("ec-mcp-links-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (read, write, outside) = (base.join("in"), base.join("out"), base.join("elsewhere"));
        let shots = read.join("shots");
        for d in [&shots, &write, &outside] {
            std::fs::create_dir_all(d).unwrap();
        }
        let red = image::RgbaImage::from_pixel(8, 8, image::Rgba([255, 0, 0, 255]));
        red.save(read.join("own-a.png")).unwrap();
        red.save(read.join("own-b.png")).unwrap();
        red.save(outside.join("secret.png")).unwrap();
        for (link, target) in [("x_0001.png", read.join("own-a.png")), ("x_0002.png", read.join("own-b.png")), ("x_0003.png", outside.join("secret.png"))] {
            std::os::unix::fs::symlink(target, shots.join(link)).unwrap();
        }
        let names = |s: &mut McpServer| -> Vec<String> {
            let project = call_json(s, "get_project", json!({}));
            project["items"].as_array().unwrap().iter().map(|i| i["name"].as_str().unwrap().to_string()).collect()
        };
        let picks = [shots.to_string_lossy().into_owned(), shots.join("x_0001.png").to_string_lossy().into_owned()];
        for pick in &picks {
            let params = json!({"command": "file.import", "params": {"paths": [pick], "sequence": true}});
            // Unconfined, the run takes the link to the outside file too.
            let mut s = McpServer::new(Backend::headless(effectcraft_host::session()));
            call_json(&mut s, "execute_command", params.clone());
            assert_eq!(names(&mut s), ["x_[0001-0003].png"], "{pick}: unconfined");
            // Confined, only the links that resolve inside the read root.
            let mut s = McpServer::new(Backend::headless(effectcraft_host::session()));
            s.backend().confine(Confinement::new(std::slice::from_ref(&read), std::slice::from_ref(&write)).unwrap());
            call_json(&mut s, "execute_command", params);
            assert_eq!(names(&mut s), ["x_[0001-0002].png"], "{pick}: confined");
        }
        let _ = std::fs::remove_dir_all(&base);
    }
}

/// The desktop app lists folders itself and doesn't know the roots: over the bridge, a command
/// that could take a link leading outside them from a folder is refused before the app sees it.
#[test]
fn bridged_automation_roots_refuse_an_import_that_would_take_a_link_leading_outside() {
    #[cfg(unix)]
    {
        use crate::confine::Confinement;
        let base = std::env::temp_dir().join(format!("ec-mcp-bridge-links-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (read, outside) = (base.join("in"), base.join("elsewhere"));
        let (mixed, own) = (read.join("mixed"), read.join("own"));
        for d in [&mixed, &own, &outside] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(read.join("a.png"), b"inside").unwrap();
        std::fs::write(outside.join("secret.png"), b"outside").unwrap();
        // `logo.png` shares the folder of `x_…` but not its run.
        for (dir, name, target) in [
            (&mixed, "x_0001.png", read.join("a.png")),
            (&mixed, "x_0002.png", outside.join("secret.png")),
            (&own, "x_0001.png", read.join("a.png")),
            (&own, "x_0002.png", read.join("a.png")),
            (&own, "logo.png", outside.join("secret.png")),
        ] {
            std::os::unix::fs::symlink(target, dir.join(name)).unwrap();
        }
        // An app that notes the commands reaching it.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let (sent, reached) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut out = stream.try_clone().unwrap();
            for line in BufReader::new(stream).lines() {
                let msg: Value = serde_json::from_str(&line.unwrap()).unwrap();
                sent.send(msg["params"]["command"].as_str().unwrap().to_string()).unwrap();
                writeln!(out, "{}", json!({"id": msg["id"], "ok": true, "result": {}})).unwrap();
            }
        });
        let mut b = Backend::bridge(&addr, crate::SignIn::None).unwrap();
        b.confine(Confinement::new(std::slice::from_ref(&read), &[]).unwrap());
        let picked = mixed.join("x_0001.png");
        let import = json!({"paths": [picked], "sequence": true});
        for (id, params) in [
            ("file.import", json!({"paths": [mixed]})),
            ("file.import", import.clone()),
            ("file.import", json!({"paths": [picked], "alphabetical": true})),
            ("file.importMultiple", json!({"paths": [mixed]})),
            ("file.importRecent", json!({"path": mixed})),
            ("mediaBrowser.import", json!({"paths": [picked]})),
            ("mediaBrowser.fileInfo", json!({"path": picked})),
            ("file.setProxy", json!({"path": picked})),
            ("layer.newModel", json!({"path": mixed})),
            ("engine.batch", json!({"steps": [{"command": "file.import", "params": import}]})),
        ] {
            let e = b.exec(id, params.clone()).unwrap_err().to_string();
            assert!(e.contains("outside the automation roots"), "{id} {params}: {e}");
            // It may ask the app about its item, but the command itself never arrives.
            assert!(!reached.try_iter().any(|c| c == id), "{id} {params} reached the app");
        }
        // The bridge refuses Replace Footage outright, but what it would take from a folder is
        // still judged the same way: a batch's replaced item counts as a sequence.
        let confinement = b.confinement().unwrap().clone();
        for (id, params) in [
            ("file.replaceFootage", json!({"path": picked, "sequence": true})),
            ("engine.batch", json!({"steps": [{"command": "file.replaceFootage", "params": {"path": picked}}]})),
        ] {
            let e = confinement.check_discovered(id, &params, &mut |query, _| Err(crate::Error::App(format!("asked {query}")))).unwrap_err().to_string();
            assert!(e.contains("outside the automation roots"), "{id} {params}: {e}");
            let e = b.exec(id, params.clone()).unwrap_err().to_string();
            assert!(e.contains("--headless"), "{id} {params}: {e}");
            assert!(!reached.try_iter().any(|c| c == id), "{id} {params} reached the app");
        }
        // What the command wouldn't take doesn't count: the one picked file, or a link outside the
        // picked file's run.
        let run = own.join("x_0001.png");
        for (id, params) in [
            ("file.import", json!({"paths": [picked]})),
            ("file.import", json!({"paths": [run], "sequence": true})),
            ("mediaBrowser.import", json!({"paths": [run]})),
            ("mediaBrowser.fileInfo", json!({"path": run})),
            ("file.setProxy", json!({"path": run})),
        ] {
            b.exec(id, params.clone()).unwrap_or_else(|e| panic!("{id} {params}: {e}"));
            assert!(reached.try_iter().any(|c| c == id), "{id} {params}");
        }
        // With the whole folder, or in alphabetical order, it takes `logo.png` too.
        for params in [json!({"paths": [own]}), json!({"paths": [run], "alphabetical": true})] {
            let e = b.exec("file.import", params.clone()).unwrap_err().to_string();
            assert!(e.contains("logo.png") && e.contains("outside the automation roots"), "{params}: {e}");
        }
        let _ = std::fs::remove_dir_all(&base);
    }
}

/// A render whose Post-Render Action imports the rendered file's run is refused over the bridge
/// while its output folder holds a link leading outside the roots: the app would list the folder
/// itself when the render ends.
#[test]
fn bridged_automation_roots_refuse_a_render_that_would_import_a_link_leading_outside() {
    #[cfg(unix)]
    {
        use crate::confine::Confinement;
        let base = std::env::temp_dir().join(format!("ec-mcp-bridge-render-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (read, write, outside) = (base.join("in"), base.join("out"), base.join("elsewhere"));
        for d in [&read, &write, &outside] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(write.join("comp_00001.png"), b"inside").unwrap();
        std::fs::write(outside.join("secret.png"), b"outside").unwrap();
        let template = write.join("comp_[#####].png").to_string_lossy().into_owned();
        // An app with one queued item that imports its output, and a project that has a file.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let (sent, reached) = std::sync::mpsc::channel();
        let queued = template.clone();
        std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut out = stream.try_clone().unwrap();
            for line in BufReader::new(stream).lines() {
                let msg: Value = serde_json::from_str(&line.unwrap()).unwrap();
                let command = msg["params"]["command"].as_str().unwrap().to_string();
                let result = match command.as_str() {
                    "renderQueue.list" => json!({"items": [{"outputPath": queued, "postRenderAction": "Import"}]}),
                    "project.summary" => json!({"path": "/p/x.ecproj"}),
                    _ => json!({}),
                };
                sent.send(command).unwrap();
                writeln!(out, "{}", json!({"id": msg["id"], "ok": true, "result": result})).unwrap();
            }
        });
        let mut b = Backend::bridge(&addr, crate::SignIn::None).unwrap();
        b.confine(Confinement::new(std::slice::from_ref(&read), std::slice::from_ref(&write)).unwrap());
        let link = write.join("comp_00010.png");
        let renders = [("renderQueue.render", json!({})), ("render.preRender", json!({"output": template}))];
        // A link to a file outside every root, then one that can't be resolved.
        for target in [outside.join("secret.png"), outside.join("missing.png")] {
            std::os::unix::fs::symlink(target, &link).unwrap();
            for (id, params) in &renders {
                let e = b.exec(id, params.clone()).unwrap_err().to_string();
                assert!(e.contains("comp_00010.png") && e.contains("leads outside the automation write roots"), "{id}: {e}");
                assert!(!reached.try_iter().any(|c| c == *id), "{id} reached the app");
            }
            std::fs::remove_file(&link).unwrap();
        }
        // A link to a file inside a write root is taken like the file itself.
        std::os::unix::fs::symlink(write.join("comp_00001.png"), &link).unwrap();
        for (id, params) in &renders {
            b.exec(id, params.clone()).unwrap_or_else(|e| panic!("{id}: {e}"));
            assert!(reached.try_iter().any(|c| c == *id), "{id} did not reach the app");
        }
        let _ = std::fs::remove_dir_all(&base);
    }
}

/// Over the bridge, a command that reads folders its parameters don't name (the project's footage
/// again, or a timeline's media) is refused when a link leading outside the roots would come with
/// a run: exactly the runs the app would read, as it says them.
#[test]
fn bridged_automation_roots_refuse_a_reload_that_would_take_a_link_leading_outside() {
    #[cfg(unix)]
    {
        use crate::confine::Confinement;
        use effectcraft_engine::project::{Footage, ItemKind, Proxy};
        let base = std::env::temp_dir().join(format!("ec-mcp-bridge-reload-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (read, outside) = (base.join("in"), base.join("elsewhere"));
        for d in [&read.join("sub"), &outside] {
            std::fs::create_dir_all(d).unwrap();
        }
        let red = image::RgbaImage::from_pixel(8, 8, image::Rgba([255, 0, 0, 255]));
        let files = ["x_0001.png", "x_0002.png", "still_0001.png", "bare_0001.png", "proxy_0001.png", "solo_0001.png"];
        for f in files.map(|f| read.join(f)).into_iter().chain([outside.join("secret.png")]) {
            red.save(f).unwrap();
        }
        // A desktop app with All Footage on and footage whose proxy was saved without metadata.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let file = |name: &str| read.join(name).to_string_lossy().into_owned();
        let original = Footage { path: file("bare_0001.png"), width: 8, height: 8, has_video: true, ..Default::default() };
        let proxy = Footage { path: file("proxy_0001.png"), has_video: true, ..Default::default() };
        std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut out = stream.try_clone().unwrap();
            let mut session = effectcraft_host::session();
            session.prefs.import.auto_reload_footage = "all".into();
            let project = std::sync::Arc::make_mut(&mut session.project);
            let id = project.add_item("bare", Default::default(), None, ItemKind::Footage(original));
            project.item_mut(id).unwrap().proxy = Some(Box::new(Proxy { footage: proxy, enabled: true }));
            for line in BufReader::new(stream).lines() {
                let msg: Value = serde_json::from_str(&line.unwrap()).unwrap();
                let p = &msg["params"];
                let mut reply = match session.execute(p["command"].as_str().unwrap(), p["params"].clone()) {
                    Ok(v) => json!({"ok": true, "result": v}),
                    Err(e) => json!({"ok": false, "error": e.to_string()}),
                };
                reply["id"] = msg["id"].clone();
                writeln!(out, "{reply}").unwrap();
            }
        });
        let mut b = Backend::bridge(&addr, crate::SignIn::None).unwrap();
        let confinement = Confinement::new(std::slice::from_ref(&read), &[]).unwrap();
        b.confine(confinement.clone());
        // The bridge refuses the commands that read the project's footage again, and Replace
        // Footage, outright. What they would take from a folder is still judged by the check of
        // folders, which is run here on its own and then the command sent to the app.
        let direct = ["file.reloadFootage", "footage.reloadChanged", "footage.check", "file.replaceFootage"];
        let checked = confinement.clone();
        let run = move |b: &mut Backend, id: &str, params: Value| -> crate::Result<Value> {
            if !direct.contains(&id) {
                return b.exec(id, params);
            }
            checked.check_discovered(id, &params, &mut |query, p| b.control("engine.execute", json!({"command": query, "params": p})))?;
            b.control("engine.execute", json!({"command": id, "params": params}))
        };
        for id in direct {
            let e = b.exec(id, json!({})).unwrap_err().to_string();
            assert!(e.contains("--headless"), "{id}: {e}");
        }
        let import = |b: &mut Backend, name: &str, sequence: bool| {
            b.exec("file.import", json!({"paths": [file(name)], "sequence": sequence})).unwrap()["items"][0].as_u64().unwrap()
        };
        let sequence = import(&mut b, "x_0001.png", true);
        let still = import(&mut b, "still_0001.png", false);
        let frames = |b: &mut Backend| b.exec("item.metadata", json!({"item": sequence})).unwrap()["item"]["sequenceFiles"].as_u64().unwrap();
        let allowed = |b: &mut Backend, id: &str, params: Value| {
            run(b, id, params.clone()).unwrap_or_else(|e| panic!("{id} {params}: {e}"));
        };
        let refused = |b: &mut Backend, id: &str, params: Value, link: &str| {
            let e = run(b, id, params.clone()).unwrap_err().to_string();
            assert!(e.contains(link) && e.contains("outside the automation roots"), "{id} {params}: {e}");
            assert_eq!(frames(b), 2, "{id} {params}");
        };
        allowed(&mut b, "file.reloadFootage", json!({"items": [sequence]}));
        allowed(&mut b, "footage.reloadChanged", json!({}));
        // Added after the import: links in the runs of the sequence, the still and the proxy.
        for name in ["x_0003.png", "still_0002.png", "proxy_0002.png"] {
            std::os::unix::fs::symlink(outside.join("secret.png"), read.join(name)).unwrap();
        }
        // Nothing changed on disk, so nothing is read again; then a frame changes.
        allowed(&mut b, "footage.reloadChanged", json!({}));
        assert_eq!(frames(&mut b), 2);
        let mut bytes = std::fs::read(read.join("x_0001.png")).unwrap();
        bytes.extend_from_slice(b"changed");
        std::fs::write(read.join("x_0001.png"), bytes).unwrap();
        refused(&mut b, "footage.reloadChanged", json!({}), "x_0003.png");
        allowed(&mut b, "project.select", json!({"items": [sequence]}));
        for (id, params) in [
            ("file.reloadFootage", json!({"items": [sequence]})),
            ("file.reloadFootage", json!({"item": sequence})),
            ("file.reloadFootage", json!({})),
            // Without `sequence` it brings the new file's run, as the item is a sequence.
            ("file.replaceFootage", json!({"item": sequence, "path": file("x_0001.png")})),
            ("file.replaceFootage", json!({"path": file("x_0001.png")})),
        ] {
            refused(&mut b, id, params, "x_0003.png");
        }
        // With the still selected, only it is read: one file, not its run.
        allowed(&mut b, "project.select", json!({"items": [still]}));
        allowed(&mut b, "file.reloadFootage", json!({}));
        allowed(&mut b, "file.replaceFootage", json!({"path": file("still_0001.png")}));
        // A still takes only its own file when it is named, too.
        allowed(&mut b, "file.reloadFootage", json!({"items": [still]}));
        allowed(&mut b, "file.replaceFootage", json!({"item": still, "path": file("still_0001.png")}));
        // The check finds runs only for what was saved without metadata: here a proxy.
        allowed(&mut b, "footage.check", json!({"items": [sequence, still], "wait": true}));
        refused(&mut b, "footage.check", json!({"wait": true}), "proxy_0002.png");
        // A timeline's media bring their runs too, however it spells them.
        for (media, link) in [("x_0001.png", "x_0003.png"), ("sub/../x_0001.png", "x_0003.png")] {
            let edl = format!(
                "TITLE: CUT\nFCM: NON-DROP FRAME\n\n001  A001     V     C        00:00:00:00 00:00:01:00 00:00:00:00 00:00:01:00\n* FROM CLIP NAME: x_0001.png\n* SOURCE FILE: {}\n",
                file(media)
            );
            std::fs::write(read.join("cut.edl"), edl).unwrap();
            refused(&mut b, "file.importTimeline", json!({"path": file("cut.edl")}), link);
        }
        let edl = std::fs::read_to_string(read.join("cut.edl")).unwrap().replace("sub/../x_0001.png", "solo_0001.png");
        std::fs::write(read.join("cut.edl"), edl).unwrap();
        allowed(&mut b, "file.importTimeline", json!({"path": file("cut.edl")}));
        for id in ["file.reloadFootage", "footage.reloadChanged", "footage.check", "file.importTimeline"] {
            let batch = json!({"steps": [{"command": id}]});
            let e = if id == "file.importTimeline" {
                b.exec("engine.batch", batch)
            } else {
                confinement.check_discovered("engine.batch", &batch, &mut |query, _| Err(crate::Error::App(format!("asked {query}")))).map(|()| Value::Null)
            }
            .unwrap_err()
            .to_string();
            assert!(e.contains("on its own"), "{id}: {e}");
        }
        // The query is held to the rules of the command it asks about.
        let e = b.exec("footage.folderReads", json!({"command": "file.importTimeline", "params": {"path": "cut.edl"}})).unwrap_err().to_string();
        assert!(e.contains("give an absolute path"), "{e}");
        // The app's own reloading of sequences can't be turned on.
        for params in [
            json!({"key": "import.autoReloadFootage", "value": "all"}),
            json!({"values": {"import/autoReloadFootage": "all"}}),
            json!({"key": "import", "value": {"autoReloadFootage": "all"}}),
        ] {
            for (id, params) in [("prefs.set", params.clone()), ("engine.batch", json!({"steps": [{"command": "prefs.set", "params": params}]}))] {
                let e = b.exec(id, params.clone()).unwrap_err().to_string();
                assert!(e.contains("All Footage"), "{id} {params}: {e}");
            }
        }
        // Sequences are not reloaded on a change unless All Footage is on.
        allowed(&mut b, "prefs.set", json!({"key": "import.autoReloadFootage", "value": "nonSequence"}));
        allowed(&mut b, "footage.reloadChanged", json!({}));
        assert_eq!(frames(&mut b), 2);
        let _ = std::fs::remove_dir_all(&base);
    }
}

/// A confined listing follows a link only while its way stays inside a root or on the way to
/// one: nothing elsewhere is looked up, not even to find that it leads back inside.
#[test]
fn automation_roots_do_not_follow_a_link_that_leads_away_from_them() {
    #[cfg(unix)]
    {
        use crate::confine::{ConfinedServices, Confinement};
        use effectcraft_engine::{FsServices, Services};
        let top = std::env::temp_dir().join(format!("ec-mcp-follow-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&top);
        std::fs::create_dir_all(top.join("real")).unwrap();
        let link = |target: std::path::PathBuf, at: std::path::PathBuf| std::os::unix::fs::symlink(target, at).unwrap();
        // Everything sits below a link, as a temp folder below macOS's `/var` does.
        let base = top.join("linked");
        link(top.join("real"), base.clone());
        let (read, alias, outside) = (base.join("in"), base.join("alias"), base.join("elsewhere"));
        let shots = read.join("shots");
        // Another folder than `in` where case counts.
        let other_case = base.join("IN");
        for d in [&shots, &outside, &other_case] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(read.join("own.png"), b"inside").unwrap();
        link(read.clone(), alias.clone());
        link(read.join("own.png"), outside.join("back.png"));
        link(read.join("own.png"), other_case.join("back.png"));
        link("../own.png".into(), shots.join("relative.png"));
        link(shots.join("relative.png"), shots.join("chain.png"));
        // Spelled through the root as it was given.
        link(alias.join("own.png"), shots.join("aliased.png"));
        link(outside.join("back.png"), shots.join("away.png"));
        link("../../elsewhere/back.png".into(), shots.join("away-relative.png"));
        link(other_case.join("back.png"), shots.join("away-case.png"));
        // A target spelled as a folder is no file.
        link("../own.png/".into(), shots.join("slash.png"));
        link("loop.png".into(), shots.join("loop.png"));
        let confined = ConfinedServices::new(std::sync::Arc::new(FsServices), Confinement::new(&[alias], &[]).unwrap());
        let mut names: Vec<String> = confined
            .list_dir(&shots.to_string_lossy())
            .iter()
            .filter_map(|p| std::path::Path::new(p).file_name().map(|n| n.to_string_lossy().into_owned()))
            .collect();
        names.sort();
        assert_eq!(names, ["aliased.png", "chain.png", "relative.png"]);
        let _ = std::fs::remove_dir_all(&top);
    }
}

/// A symbolic link inside the read root, read once while it pointed inside, is checked again
/// on every read: pointed outside afterwards, its footage must not come back once the frame
/// cache is emptied.
#[cfg(unix)]
#[test]
fn automation_roots_check_relinked_footage_again() {
    use crate::confine::Confinement;
    let base = std::env::temp_dir().join(format!("ec-mcp-relink-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let (read, write, outside) = (base.join("in"), base.join("out"), base.join("elsewhere"));
    for d in [&read, &write, &outside] {
        std::fs::create_dir_all(d).unwrap();
    }
    image::RgbaImage::from_pixel(8, 8, image::Rgba([0, 0, 255, 255])).save(read.join("own.png")).unwrap();
    image::RgbaImage::from_pixel(8, 8, image::Rgba([255, 0, 0, 255])).save(outside.join("secret.png")).unwrap();
    let link = read.join("link.png");
    std::os::unix::fs::symlink(read.join("own.png"), &link).unwrap();
    let link_path = link.to_string_lossy().into_owned();
    let project = read.join("relink.ecproj").to_string_lossy().into_owned();
    {
        let mut s = McpServer::new(Backend::headless(effectcraft_host::session()));
        call_json(&mut s, "execute_command", json!({"command": "comp.new", "params": {"name": "C", "width": 8, "height": 8}}));
        let imported = call_json(&mut s, "execute_command", json!({"command": "file.import", "params": {"paths": [link_path]}}));
        let item = imported["items"][0].as_u64().or_else(|| imported["item"].as_u64()).unwrap_or_else(|| panic!("{imported}"));
        call_json(&mut s, "execute_command", json!({"command": "layer.addItem", "params": {"comp": "C", "item": item}}));
        call_json(&mut s, "save_project", json!({"path": project}));
    }
    // The middle pixel of comp C.
    let pixel = |s: &mut McpServer| {
        let (c, err) = call(s, "render_frame", json!({"comp": "C"}));
        assert!(!err, "{c:?}");
        let png = base64::decode(c[0]["data"].as_str().unwrap()).unwrap();
        image::load_from_memory(&png).unwrap().to_rgba8().get_pixel(4, 4).0
    };
    let mut s = McpServer::new(Backend::headless(effectcraft_host::session()));
    s.backend().confine(Confinement::new(std::slice::from_ref(&read), std::slice::from_ref(&write)).unwrap());
    call_json(&mut s, "open_project", json!({"path": project}));
    let px = pixel(&mut s);
    assert!(px[2] > 200 && px[0] < 50, "the link pointing inside renders: {px:?}");
    std::fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink(outside.join("secret.png"), &link).unwrap();
    call_json(&mut s, "execute_command", json!({"command": "edit.purge", "params": {"what": "memory"}}));
    let px = pixel(&mut s);
    assert!(!(px[0] > 200 && px[3] > 200), "the link pointed outside afterwards was read: {px:?}");
    let _ = std::fs::remove_dir_all(&base);
}

/// Exporting a repro must not write to the settings store outside the automation roots.
#[test]
fn confined_repro_export_requires_an_explicit_writable_path() {
    use crate::confine::Confinement;
    use effectcraft_engine::config::{ConfigStore, MemoryConfig};
    use std::sync::Arc;

    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(MemoryConfig::default());
    let session = Session { config: Some(store.clone()), ..Default::default() };
    let mut s = McpServer::new(Backend::headless(session));
    s.backend().confine(Confinement::new(&[], &[dir.path().to_path_buf()]).unwrap());
    for params in [json!({}), json!({"path": null}), json!({"path": []}), json!({"path": [dir.path().join("repro.jsonl")]})] {
        let (content, error) = call(&mut s, "execute_command", json!({"command": "help.exportRepro", "params": params}));
        assert!(error, "{content:?}");
        assert!(store.list("Repros").is_empty(), "implicit settings-store writes must be refused");
    }
    let path = dir.path().join("repro.jsonl");
    call_json(&mut s, "execute_command", json!({"command": "help.exportRepro", "params": {"path": path}}));
    assert!(path.is_file());
    let journal = call_json(&mut s, "execute_command", json!({"command": "journal.export"}));
    assert!(journal["script"].is_string(), "in-memory exports need no write root");
    assert!(store.list("Repros").is_empty());
}

// ------------------------------------------------------------------ contact sheets (#3593)

/// A 64 × 64 comp with a white solid fading in from 0 s to 2 s: each time renders another grey.
/// Returns the comp's id.
fn fading_comp(s: &mut McpServer) -> Value {
    call_json(s, "execute_command", json!({"command": "comp.new", "params": {"name": "Fade", "width": 64, "height": 64, "duration": 4}}));
    let l = call_json(s, "execute_command", json!({"command": "layer.newSolid", "params": {"color": "#ffffff", "width": 64, "height": 64}}))["layer"].clone();
    let keys = json!([{"time": 0, "value": 0}, {"time": 2, "value": 100}]);
    call_json(s, "add_keyframe", json!({"layer": l, "path": "transform/opacity", "keys": keys, "interpolation": "linear"}));
    call_json(s, "get_comp", json!({}))["id"].clone()
}

/// The image and the metadata of a successful render reply.
fn image_reply(c: &[Value]) -> (image::RgbaImage, Value) {
    assert_eq!(c.len(), 2, "one image and its metadata: {c:?}");
    assert_eq!(c[0]["type"], "image");
    assert_eq!(c[0]["mimeType"], "image/png");
    let png = base64::decode(c[0]["data"].as_str().unwrap()).unwrap();
    (image::load_from_memory(&png).unwrap().to_rgba8(), serde_json::from_str(c[1]["text"].as_str().unwrap()).unwrap())
}

#[test]
fn render_tools_list_the_contact_sheet_arguments() {
    let mut s = server();
    let tools = rpc(&mut s, 1, "tools/list", json!({}));
    let preview = tools["tools"].as_array().unwrap().iter().find(|t| t["name"] == "render_preview").unwrap();
    assert!(preview["inputSchema"]["properties"].get("path").is_none(), "render_preview still writes no file");
    assert_eq!(preview["annotations"]["readOnlyHint"], true);
}

/// One call, one PNG: the frames at the times given, row by row in that order (#3593).
#[test]
fn times_render_one_contact_sheet_in_the_order_given() {
    let mut s = server();
    let comp = fading_comp(&mut s);
    let tool = "render_frame";
    let (c, err) = call(&mut s, tool, json!({"times": [2, 0, 1], "max_side": 16, "labels": false}));
    assert!(!err, "{tool}: {c:?}");
    let (sheet, info) = image_reply(&c);
    assert_eq!(
        info,
        json!({"comp": comp, "times": [2.0, 0.0, 1.0], "columns": 2, "rows": 2, "cellWidth": 16, "cellHeight": 16, "width": 32, "height": 32}),
        "{tool}"
    );
    assert_eq!(sheet.dimensions(), (32, 32), "{tool}");
    let grey = |x, y| sheet.get_pixel(x, y).0[0];
    let (end, start, mid) = (grey(8, 8), grey(24, 8), grey(8, 24));
    assert!(end > mid && mid > start, "{tool}: 2 s, 0 s, 1 s in reading order: {end} {start} {mid}");
    assert_eq!(sheet.get_pixel(24, 24).0, [0, 0, 0, 255], "{tool}: the cell without a frame is black");
    let (single, _) = image_reply(&call(&mut s, "render_frame", json!({"time": 2, "max_side": 16})).0);
    assert!(single.enumerate_pixels().all(|(x, y, p)| sheet.get_pixel(x, y) == p), "{tool}");
    let (c, err) = call(&mut s, "render_frame", json!({"times": [0, 0.5, 1, 1.5], "columns": 4, "max_side": 64}));
    assert!(!err, "{c:?}");
    let (sheet, info) = image_reply(&c);
    assert_eq!((info["columns"].as_u64(), info["rows"].as_u64(), info["width"].as_u64(), info["height"].as_u64()), (Some(4), Some(1), Some(256), Some(64)));
    assert_eq!((info["cellWidth"].as_u64(), info["cellHeight"].as_u64()), (Some(64), Some(64)));
    assert_eq!(sheet.dimensions(), (256, 64));
    let (plain, _) = image_reply(&call(&mut s, "render_frame", json!({"times": [0, 0.5, 1, 1.5], "columns": 4, "max_side": 64, "labels": false})).0);
    assert_ne!(sheet.get_pixel(2, 2), plain.get_pixel(2, 2), "a label in the corner");
    assert_eq!(sheet.get_pixel(32, 40), plain.get_pixel(32, 40), "the rest is the frame");
    let info = call_json(&mut s, "render_frame", json!({"times": [0, 1], "max_side": 16, "inline": false}));
    assert_eq!(info["width"], 32);
}

#[test]
fn contact_sheet_arguments_are_checked() {
    let mut s = server();
    fading_comp(&mut s);
    let too_many: Vec<f64> = (0..=crate::sheet::MAX_CELLS).map(|i| i as f64 / 100.0).collect();
    for (args, want) in [
        (json!({"time": 1, "times": [0, 1]}), "give `time` or `times`, not both"),
        (json!({"times": []}), "`times` is empty"),
        (json!({"times": too_many}), "at most 64"),
        (json!({"times": 1}), "must be an array"),
        (json!({"times": [0, "1"]}), "comp times in seconds"),
        (json!({"times": [0, 1], "columns": 0}), "at least 1"),
        (json!({"times": [0, 1], "columns": 1.5}), "at least 1"),
        (json!({"columns": 2}), "give `times`"),
        (json!({"labels": false}), "give `times`"),
        (json!({"times": [0, 1], "labels": "no"}), "`labels` must be true or false"),
        (json!({"times": [0, 1], "labels": 0}), "`labels` must be true or false"),
    ] {
        let tool = "render_frame";
        let (c, err) = call(&mut s, tool, args.clone());
        let text = c[0]["text"].as_str().unwrap();
        assert!(err && text.contains(want), "{tool} {args}: {text}");
    }
    call_json(&mut s, "execute_command", json!({"command": "comp.new", "params": {"name": "Wide", "width": 3000, "height": 8}}));
    let (c, err) = call(&mut s, "render_frame", json!({"comp": "Wide", "times": [0, 0, 0], "columns": 3, "max_side": 0}));
    let text = c[0]["text"].as_str().unwrap();
    assert!(err && text.contains("over 7680 pixels"), "{text}");
}

/// With `times`, cells default to 320 pixels on their longest side, so 64 frames of a 16:9 comp
/// make a sheet 2560 pixels wide, not 7680; a single frame still defaults to 960.
#[test]
fn contact_sheet_cells_default_to_320_pixels() {
    let mut s = server();
    call_json(&mut s, "execute_command", json!({"command": "comp.new", "params": {"name": "HD", "width": 1280, "height": 720}}));
    let tool = "render_frame";
    let (c, err) = call(&mut s, tool, json!({"times": [0, 1, 2, 3]}));
    assert!(!err, "{tool}: {c:?}");
    let (sheet, info) = image_reply(&c);
    assert_eq!((info["cellWidth"].as_u64(), info["cellHeight"].as_u64()), (Some(320), Some(180)), "{tool}");
    assert_eq!(sheet.dimensions(), (640, 360), "{tool}");
    let (sheet, info) = image_reply(&call(&mut s, tool, json!({"times": [0, 1], "max_side": 640})).0);
    assert_eq!((info["cellWidth"].as_u64(), sheet.dimensions()), (Some(640), (1280, 360)), "{tool}");
    let (frame, _) = image_reply(&call(&mut s, tool, json!({"time": 0})).0);
    assert_eq!(frame.dimensions(), (960, 540), "{tool}: a single frame keeps its default");
}

/// Without `times` the reply is the single frame it always was.
#[test]
fn without_times_render_tools_return_a_single_frame() {
    let mut s = server();
    let comp = fading_comp(&mut s);
    let tool = "render_frame";
    let (c, err) = call(&mut s, tool, json!({"time": 2, "max_side": 16}));
    assert!(!err, "{tool}: {c:?}");
    let (img, info) = image_reply(&c);
    assert_eq!(info, json!({"comp": comp, "time": 2.0, "width": 16, "height": 16}), "{tool}");
    assert!(img.pixels().all(|p| p.0 == [255, 255, 255, 255]), "{tool}: no label on a single frame");
}

/// A sheet's `path` goes through the same checks as a frame's: the automation roots and the
/// files the project reads refuse it with the same message, before anything is written.
#[test]
fn contact_sheet_path_is_checked_like_a_frames() {
    use crate::confine::Confinement;
    let base = std::env::temp_dir().join(format!("ec-mcp-sheet-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let (read, write) = (base.join("read"), base.join("write"));
    for dir in [&read, &write] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let mut s = server();
    s.backend().confine(Confinement::new(std::slice::from_ref(&read), std::slice::from_ref(&write)).unwrap());
    fading_comp(&mut s);
    let project = write.join("Sheet.ecproj");
    call_json(&mut s, "save_project", json!({"path": project}));
    let saved = std::fs::read(&project).unwrap();
    let refused = [base.join("outside.png"), read.join("read-only.png"), std::path::PathBuf::from("relative-sheet.png"), project.clone()];
    for path in &refused {
        let (frame, frame_err) = call(&mut s, "render_frame", json!({"time": 1, "path": path, "inline": false}));
        let (sheet, sheet_err) = call(&mut s, "render_frame", json!({"times": [0, 1], "path": path, "inline": false}));
        assert!(frame_err && sheet_err, "{}: {frame:?} {sheet:?}", path.display());
        assert_eq!(sheet[0]["text"], frame[0]["text"], "{}", path.display());
    }
    for path in &refused[..3] {
        assert!(!path.exists(), "{} was written", path.display());
    }
    assert_eq!(std::fs::read(&project).unwrap(), saved, "the project file is as it was");
    // Inside a write root the sheet is written.
    let out = write.join("sheet.png");
    let info = call_json(&mut s, "render_frame", json!({"times": [0, 1, 2], "max_side": 16, "path": out, "inline": false}));
    assert_eq!(info["path"], json!(out));
    assert_eq!(png_size(&std::fs::read(&out).unwrap()), Some((32, 32)));
    let _ = std::fs::remove_dir_all(&base);
}

/// Bridged, the app renders each cell and the sheet comes back inline; the app only saves frames
/// it renders, so a sheet's `path` is refused and nothing is written.
#[test]
fn bridged_contact_sheet_comes_back_inline() {
    let port = fake_app();
    let mut s = McpServer::new(Backend::bridge(&port.to_string(), crate::SignIn::None).unwrap());
    call_json(&mut s, "execute_command", json!({"command": "comp.new", "params": {"width": 8, "height": 4}}));
    let (c, err) = call(&mut s, "render_frame", json!({"times": [0, 0.5, 1]}));
    assert!(!err, "{c:?}");
    // The fake app renders every frame 4 × 2.
    let (sheet, info) = image_reply(&c);
    assert_eq!(sheet.dimensions(), (8, 4));
    assert_eq!(
        (info["columns"].as_u64(), info["rows"].as_u64(), info["cellWidth"].as_u64(), info["cellHeight"].as_u64()),
        (Some(2), Some(2), Some(4), Some(2))
    );
    let out = std::env::temp_dir().join(format!("ec-mcp-bridged-sheet-{}.png", std::process::id()));
    let (c, err) = call(&mut s, "render_frame", json!({"times": [0, 1], "path": out, "inline": false}));
    let text = c[0]["text"].as_str().unwrap();
    assert!(err && text.contains("headless"), "{text}");
    assert!(!out.exists());
}

/// A bridged cell keeps the time it was asked for when the app's reply leaves `time` out, so its
/// label and the metadata never claim 0 s.
#[test]
fn bridged_contact_sheet_keeps_the_times_asked_for() {
    let port = fake_app_with(|session, p| {
        let mut reply = fake_render_frame(session, p);
        reply["result"].as_object_mut().unwrap().remove("time");
        reply
    });
    let mut s = McpServer::new(Backend::bridge(&port.to_string(), crate::SignIn::None).unwrap());
    let info = call_json(&mut s, "render_frame", json!({"times": [1.5, 0.25, 3], "inline": false}));
    assert_eq!(info["times"], json!([1.5, 0.25, 3.0]));
}

#[test]
fn stdio_batch_transcript() {
    let input = concat!(
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"protocolVersion\":\"2025-06-18\"}}\n",
        "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n",
        "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/cancelled\",\"params\":{\"requestId\":1,\"reason\":\"client\"}}\n",
        "[]\n",
        "[{\"jsonrpc\":\"2.0\",\"method\":\"notifications/cancelled\",\"params\":{\"requestId\":9}}]\n",
        "[{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ping\"},{\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\"}]\n",
        "{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"ping\",\"params\":{}}\n"
    );
    let mut s = server();
    let mut out = Vec::new();
    s.serve(std::io::Cursor::new(input), &mut out).unwrap();

    let replies: Vec<Value> = String::from_utf8(out).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(replies.len(), 4, "{replies:?}");
    assert_eq!(replies[0]["id"], 1);
    assert_eq!(replies[0]["result"]["serverInfo"]["name"], "effectcraft");
    assert_eq!(replies[1]["id"], Value::Null);
    assert_eq!(replies[1]["error"]["code"], -32600);
    assert_eq!(replies[2], json!([{"jsonrpc": "2.0", "id": 2, "result": {}}]));
    assert_eq!(replies[3], json!({"jsonrpc": "2.0", "id": 3, "result": {}}));
}

/// A session that imports files and renders with an exporter that writes its file at once.
fn rendering_session() -> Session {
    let mut session = effectcraft_host::session();
    session.exporter = Some(std::sync::Arc::new(SlowExporter { steps: 0, gate: None }));
    session
}

/// Imports `footage` and shows it in comp `C`.
fn comp_with_footage(s: &mut McpServer, footage: &std::path::Path) {
    call_json(s, "execute_command", json!({"command": "comp.new", "params": {"name": "C", "width": 8, "height": 8}}));
    let imported = call_json(s, "execute_command", json!({"command": "file.import", "params": {"paths": [footage]}}));
    let item = imported["items"][0].as_u64().or_else(|| imported["item"].as_u64()).unwrap_or_else(|| panic!("{imported}"));
    call_json(s, "execute_command", json!({"command": "layer.addItem", "params": {"comp": "C", "item": item}}));
}

/// Queues comp `C` to `out`; returns the queue item's id.
fn queue_comp(s: &mut McpServer, out: &std::path::Path) -> u64 {
    call_json(s, "execute_command", json!({"command": "renderQueue.add", "params": {"comp": "C", "output": out}}));
    call_json(s, "execute_command", json!({"command": "renderQueue.list"}))["items"][0]["id"].as_u64().unwrap()
}

/// Queue the item again (a refused item is left failed).
fn requeue(s: &mut McpServer, item: u64) {
    call_json(s, "execute_command", json!({"command": "renderQueue.setRender", "params": {"item": item, "render": true}}));
}

/// The text of an error reply.
fn error_text(s: &mut McpServer, name: &str, args: Value) -> String {
    let (c, err) = call(s, name, args);
    assert!(err, "expected an error: {c:?}");
    c[0]["text"].as_str().unwrap().to_string()
}

/// #4365: a render that would leave out footage fails instead of writing the file, over
/// `execute_command`, `command_run` and inside a `batch`; `allowMissing` renders it anyway.
#[test]
fn a_render_with_missing_footage_fails_over_mcp_unless_allowed() {
    let dir = std::env::temp_dir().join(format!("ec-mcp-missing-footage-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let (clip, out) = (dir.join("clip.png"), dir.join("out.mp4"));
    image::RgbaImage::from_pixel(8, 8, image::Rgba([255, 0, 0, 255])).save(&clip).unwrap();
    let mut s = McpServer::new(Backend::headless(rendering_session()));
    comp_with_footage(&mut s, &clip);
    let item = queue_comp(&mut s, &out);
    std::fs::remove_file(&clip).unwrap();

    let e = error_text(&mut s, "execute_command", json!({"command": "renderQueue.render"}));
    assert!(e.contains("clip.png") && e.contains("is missing") && e.contains("allowMissing"), "{e}");
    assert!(!out.exists(), "nothing was written");
    requeue(&mut s, item);
    let e = error_text(&mut s, "command_run", json!({"id": "renderQueue.render", "params": {"wait": true}}));
    assert!(e.contains("clip.png"), "{e}");
    requeue(&mut s, item);
    let e = error_text(&mut s, "batch", json!({"steps": [{"command": "renderQueue.render"}]}));
    assert!(e.contains("clip.png"), "a render inside a batch: {e}");
    assert!(!out.exists());

    requeue(&mut s, item);
    call_json(&mut s, "command_run", json!({"id": "renderQueue.render", "params": {"allowMissing": true}}));
    assert!(out.exists(), "allowMissing renders without the footage");
    let _ = std::fs::remove_dir_all(&dir);
}

/// #4365: footage a project names outside the read roots is not read, so a render that needs it
/// fails (its file is there, so only the roots keep it out) unless `allowMissing` is given.
#[test]
fn a_render_with_footage_outside_the_read_roots_fails_unless_allowed() {
    use crate::confine::Confinement;
    let base = std::env::temp_dir().join(format!("ec-mcp-roots-footage-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let (read, write, outside) = (base.join("in"), base.join("out"), base.join("elsewhere"));
    for d in [&read, &write, &outside] {
        std::fs::create_dir_all(d).unwrap();
    }
    let secret = outside.join("secret.png");
    image::RgbaImage::from_pixel(8, 8, image::Rgba([255, 0, 0, 255])).save(&secret).unwrap();
    // A project in the read root that shows the outside file, made without roots.
    let project = read.join("p.ecproj");
    let mut s = McpServer::new(Backend::headless(rendering_session()));
    comp_with_footage(&mut s, &secret);
    call_json(&mut s, "save_project", json!({"path": project}));

    let mut s = McpServer::new(Backend::headless(rendering_session()));
    s.backend().confine(Confinement::new(std::slice::from_ref(&read), std::slice::from_ref(&write)).unwrap());
    call_json(&mut s, "open_project", json!({"path": project}));
    let out = write.join("out.mp4");
    let item = queue_comp(&mut s, &out);
    let e = error_text(&mut s, "execute_command", json!({"command": "renderQueue.render"}));
    assert!(e.contains("outside the automation read roots"), "{e}");
    assert!(!out.exists(), "nothing was written");
    requeue(&mut s, item);
    call_json(&mut s, "execute_command", json!({"command": "renderQueue.render", "params": {"allowMissing": true}}));
    assert!(out.exists());
    let _ = std::fs::remove_dir_all(&base);
}

/// #4365: the missing-footage default also holds when a batch step takes its params from an earlier
/// result (refused: the default cannot be set on what is not known yet) and when `allowMissing`
/// is `null` (unset, so off); a value that is neither is the engine's to refuse.
#[test]
fn the_missing_footage_default_holds_for_reference_params_and_null() {
    let dir = std::env::temp_dir().join(format!("ec-mcp-missing-default-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let (clip, out) = (dir.join("clip.png"), dir.join("out.mp4"));
    image::RgbaImage::from_pixel(8, 8, image::Rgba([255, 0, 0, 255])).save(&clip).unwrap();
    let mut s = McpServer::new(Backend::headless(rendering_session()));
    comp_with_footage(&mut s, &clip);
    let item = queue_comp(&mut s, &out);
    std::fs::remove_file(&clip).unwrap();

    let steps = json!({"steps": [{"command": "renderQueue.list"}, {"command": "renderQueue.render", "params": "$1"}]});
    let e = error_text(&mut s, "batch", steps);
    assert!(e.contains("not a reference"), "{e}");
    assert!(!out.exists(), "nothing was rendered");
    let e = error_text(&mut s, "execute_command", json!({"command": "renderQueue.render", "params": {"allowMissing": null}}));
    assert!(e.contains("clip.png") && e.contains("is missing"), "{e}");
    requeue(&mut s, item);
    let steps = json!({"steps": [{"command": "renderQueue.render", "params": {"allowMissing": null}}]});
    let e = error_text(&mut s, "batch", steps);
    assert!(e.contains("clip.png"), "{e}");
    requeue(&mut s, item);
    let e = error_text(&mut s, "execute_command", json!({"command": "renderQueue.render", "params": {"allowMissing": "false"}}));
    assert!(e.contains("allowMissing"), "{e}");
    assert!(!out.exists());
    let _ = std::fs::remove_dir_all(&dir);
}

/// `undo` and `redo` declare `steps` as an integer, which JSON Schema satisfies with `2.0`; a
/// count the tool cannot read is refused, not read as one step (and `get_layer`'s `depth` the same).
#[test]
fn whole_number_arguments_written_as_doubles_are_read_as_integers() {
    let mut s = server();
    let exec = |s: &mut McpServer, command: &str, params: Value| call_json(s, "execute_command", json!({"command": command, "params": params}));
    exec(&mut s, "comp.new", json!({"name": "Main"}));
    let layer = exec(&mut s, "layer.newSolid", json!({"name": "one"}))["layer"].clone();
    exec(&mut s, "layer.newSolid", json!({"name": "two"}));
    exec(&mut s, "layer.newSolid", json!({"name": "three"}));
    let undo_stack = |s: &mut McpServer| call_json(s, "get_project", json!({}))["undo"].as_array().unwrap().len();
    let before = undo_stack(&mut s);

    let u = call_json(&mut s, "undo", json!({"steps": 2.0}));
    assert_eq!(u["steps"], 2);
    assert_eq!(undo_stack(&mut s), before - 2);
    let r = call_json(&mut s, "redo", json!({"steps": 2.0}));
    assert_eq!(r["steps"], 2);
    assert_eq!(undo_stack(&mut s), before);

    for bad in [json!(0), json!(0.0), json!(2.5), json!(-1), json!("2"), json!(true)] {
        for tool in ["undo", "redo"] {
            let (content, err) = call(&mut s, tool, json!({"steps": bad}));
            let text = content[0]["text"].as_str().unwrap();
            assert!(err && text.contains("`steps`"), "{tool} {bad}: {text}");
        }
        assert_eq!(undo_stack(&mut s), before, "a refused call changes nothing");
    }

    let whole = call_json(&mut s, "get_layer", json!({"layer": layer, "depth": 1}));
    let double = call_json(&mut s, "get_layer", json!({"layer": layer, "depth": 1.0}));
    assert_eq!(whole["properties"], double["properties"]);
    let (content, err) = call(&mut s, "get_layer", json!({"layer": layer, "depth": 1.5}));
    assert!(err && content[0]["text"].as_str().unwrap().contains("`depth`"), "{content:?}");
}

/// `max_side` is a size in 32 bits. One beyond `u32::MAX` is refused, in either spelling, before
/// anything renders or is written; it used to wrap (`2^32` to `0`, which is full size, and
/// `2^32 + 960` to `960`). `u32::MAX` and an explicit `0` (full size) keep working.
#[test]
fn render_frame_refuses_a_max_side_beyond_u32_before_rendering() {
    let dir = std::env::temp_dir().join(format!("ec-mcp-max-side-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut s = server();
    call_json(&mut s, "execute_command", json!({"command": "comp.new", "params": {"name": "Wide", "width": 1200, "height": 8}}));
    let width = |s: &mut McpServer, args: Value| {
        let (c, err) = call(s, "render_frame", args.clone());
        assert!(!err, "{args}: {c:?}");
        png_size(&base64::decode(c[0]["data"].as_str().unwrap()).unwrap()).unwrap().0
    };
    let max = u64::from(u32::MAX);
    assert_eq!(width(&mut s, json!({})), 960, "the default limit");
    for max_side in [json!(0), json!(0.0), json!(max), json!(max as f64)] {
        assert_eq!(width(&mut s, json!({"max_side": max_side})), 1200, "{max_side} is no limit");
    }
    for max_side in [json!(max + 1), json!((max + 1) as f64), json!(max + 961), json!((max + 961) as f64)] {
        let out = dir.join("frame.png");
        let text = error_text(&mut s, "render_frame", json!({"max_side": max_side, "path": out, "inline": false}));
        assert!(text.contains("`max_side`") && text.contains("4294967295"), "{max_side}: {text}");
        assert!(!out.exists(), "{max_side}: nothing was written");
        let text = error_text(&mut s, "render_frame", json!({"max_side": max_side, "times": [0, 1]}));
        assert!(text.contains("`max_side`"), "{max_side}: {text}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// `screenshot` reads `max_side` the same way: beyond `u32::MAX` is refused before the app is
/// asked to capture anything, `u32::MAX` and `0` still work.
#[test]
fn screenshot_refuses_a_max_side_beyond_u32_before_capturing() {
    let dir = std::env::temp_dir().join(format!("ec-mcp-shot-max-side-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let port = fake_app();
    let mut s = McpServer::new(Backend::bridge(&port.to_string(), crate::SignIn::None).unwrap());
    let max = u64::from(u32::MAX);
    for max_side in [json!(0), json!(0.0), json!(max), json!(max as f64)] {
        let (c, err) = call(&mut s, "screenshot", json!({"max_side": max_side}));
        assert!(!err, "{max_side}: {c:?}");
        assert_eq!(png_size(&base64::decode(c[0]["data"].as_str().unwrap()).unwrap()), Some((8, 8)), "{max_side}");
    }
    for max_side in [json!(max + 1), json!((max + 1) as f64), json!(max + 5), json!((max + 5) as f64)] {
        let out = dir.join("shot.png");
        let text = error_text(&mut s, "screenshot", json!({"max_side": max_side, "path": out}));
        assert!(text.contains("`max_side`") && text.contains("4294967295"), "{max_side}: {text}");
        assert!(!out.exists(), "{max_side}: nothing was captured");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The `undo`, `redo` and `history` tools pass `expect` on: a state id that is not the current
/// one is refused, naming both ids and changing nothing; the current one works as without it.
#[test]
fn undo_redo_and_history_tools_refuse_a_wrong_expect() {
    let mut s = server();
    call_json(&mut s, "execute_command", json!({"command": "comp.new", "params": {"name": "Main"}}));
    let current = |s: &mut McpServer| -> String {
        let h = call_json(s, "history", json!({}));
        h["states"].as_array().unwrap().iter().find(|n| n["current"] == true).unwrap()["id"].as_str().unwrap().to_string()
    };
    let solid = |s: &mut McpServer, name: &str| {
        call_json(s, "execute_command", json!({"command": "layer.newSolid", "params": {"name": name, "color": "#ff0000", "width": 10, "height": 10}}));
    };
    solid(&mut s, "A");
    let a = current(&mut s);
    solid(&mut s, "B");
    let b = current(&mut s);

    let (c, err) = call(&mut s, "undo", json!({"expect": a}));
    let text = c[0]["text"].as_str().unwrap();
    assert!(err && text.contains(&format!("`{a}`")) && text.contains(&format!("`{b}`")), "{c:?}");
    assert_eq!(current(&mut s), b, "a refused undo changes nothing");
    call_json(&mut s, "undo", json!({"expect": b}));
    assert_eq!(current(&mut s), a);

    let (c, err) = call(&mut s, "redo", json!({"expect": b}));
    assert!(err && c[0]["text"].as_str().unwrap().contains(&format!("`{b}`")), "{c:?}");
    assert_eq!(current(&mut s), a);
    call_json(&mut s, "redo", json!({"expect": a}));
    assert_eq!(current(&mut s), b);

    let (c, err) = call(&mut s, "history", json!({"goto": a, "expect": a}));
    assert!(err && c[0]["text"].as_str().unwrap().contains(&format!("`{b}`")), "{c:?}");
    assert_eq!(current(&mut s), b);
    call_json(&mut s, "history", json!({"goto": a, "expect": b}));
    assert_eq!(current(&mut s), a);
}

/// The id of the current state in the `history` tool's listing.
fn current_state(s: &mut McpServer) -> String {
    let h = call_json(s, "history", json!({}));
    h["states"].as_array().unwrap().iter().find(|n| n["current"] == true).unwrap()["id"].as_str().unwrap().to_string()
}

fn new_solid(s: &mut McpServer, name: &str) {
    call_json(s, "execute_command", json!({"command": "layer.newSolid", "params": {"name": name, "color": "#ff0000", "width": 10, "height": 10}}));
}

/// Several steps with `expect` are one guarded call: a wrong id refuses all of them, an id read
/// before another controller's edit refuses the next call and leaves that edit alone, and when the
/// history runs out `steps` in the answer says how many were taken.
#[test]
fn multi_step_undo_and_redo_are_guarded_as_one_call() {
    let mut s = server();
    call_json(&mut s, "execute_command", json!({"command": "comp.new", "params": {"name": "Main"}}));
    new_solid(&mut s, "A");
    let a = current_state(&mut s);
    new_solid(&mut s, "B");
    new_solid(&mut s, "C");
    let c = current_state(&mut s);

    let (r, err) = call(&mut s, "undo", json!({"steps": 2, "expect": a}));
    let text = r[0]["text"].as_str().unwrap();
    assert!(err && text.contains(&format!("`{a}`")) && text.contains(&format!("`{c}`")), "{r:?}");
    assert_eq!(current_state(&mut s), c, "a refused call takes back no step");

    let done = call_json(&mut s, "undo", json!({"steps": 2, "expect": c}));
    assert_eq!(done["steps"], 2, "{done}");
    assert_eq!(current_state(&mut s), a);
    // Only two steps can be put back: the answer counts them.
    let done = call_json(&mut s, "redo", json!({"steps": 5, "expect": a}));
    assert_eq!(done["steps"], 2, "{done}");
    assert_eq!(current_state(&mut s), c);

    // Another controller edits after the id was read: the guarded call is refused and the edit
    // stays, instead of being the target of a later step.
    call_json(&mut s, "undo", json!({"expect": c}));
    let held = current_state(&mut s);
    new_solid(&mut s, "D");
    let d = current_state(&mut s);
    let (r, err) = call(&mut s, "undo", json!({"steps": 2, "expect": held}));
    let text = r[0]["text"].as_str().unwrap();
    assert!(err && text.contains(&format!("`{held}`")) && text.contains(&format!("`{d}`")), "{r:?}");
    assert_eq!(current_state(&mut s), d);
}

/// Bridged, the tool sends one `engine.execute` for all steps, carrying `steps` and the guard, so
/// an edit by the window or another controller cannot fall between two requests; an id that is no
/// longer current comes back as the app's refusal and nothing is taken back.
#[test]
fn bridged_multi_step_undo_is_one_guarded_request() {
    let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let port = fake_app_logged(fake_render_frame, Some(log.clone()));
    let mut s = McpServer::new(Backend::bridge(&port.to_string(), crate::SignIn::None).unwrap());
    call_json(&mut s, "execute_command", json!({"command": "comp.new", "params": {"name": "Main"}}));
    for name in ["A", "B", "C"] {
        new_solid(&mut s, name);
    }
    let c = current_state(&mut s);
    let requests = |command: &str| -> Vec<Value> {
        let log = log.lock().unwrap();
        log.iter().filter(|m| m["method"] == "engine.execute" && m["params"]["command"] == command).map(|m| m["params"]["params"].clone()).collect()
    };

    let done = call_json(&mut s, "undo", json!({"steps": 2, "expect": c}));
    assert_eq!(done["steps"], 2, "{done}");
    assert_eq!(requests("edit.undo"), [json!({"steps": 2, "expect": c})], "one request for both steps");

    // The id read before another controller's edit no longer matches: the app refuses the request.
    let held = current_state(&mut s);
    new_solid(&mut s, "D");
    let d = current_state(&mut s);
    let (r, err) = call(&mut s, "undo", json!({"steps": 2, "expect": held}));
    let text = r[0]["text"].as_str().unwrap();
    assert!(err && text.contains(&format!("`{held}`")) && text.contains(&format!("`{d}`")), "{r:?}");
    assert_eq!(current_state(&mut s), d, "the other edit was not taken back");
    assert_eq!(requests("edit.undo").len(), 2, "the refused call was one request too");
}

#[test]
fn confined_quick_launcher_target_resolution_checks_the_clients_read_roots() {
    use crate::confine::Confinement;
    use effectcraft_engine::launcher::{Favorite, Target};
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    std::fs::create_dir(&root).unwrap();
    let mut b = Backend::headless(Session::default());
    b.with_session(|s| {
        s.execute("comp.new", json!({"name": "Main", "width": 64, "height": 36})).unwrap();
        let layer = s.execute("layer.newSolid", json!({"name": "Box", "color": "#ff0000"})).unwrap()["layer"].as_u64().unwrap();
        s.execute("layer.select", json!({"layers": [layer]})).unwrap();
        s.launcher.favorites.push(Favorite { target: Target::UserPreset("../outside.ecpreset".into()), shortcut: String::new() });
        s.launcher.favorites.push(Favorite { target: Target::Effect("ec.blur.gaussian".into()), shortcut: String::new() });
    })
    .unwrap();
    b.confine(Confinement::new(std::slice::from_ref(&root), &[]).unwrap());
    // A favorite that resolves to a user preset outside the client's roots is refused without
    // disclosing the path (the headless session's gate enforces this at execution).
    let err = b.exec("quickLauncher.apply", json!({"favorite": 0})).unwrap_err().to_string();
    assert!(!err.contains("outside.ecpreset"), "the resolved path is not disclosed: {err}");
    // A query skips the hidden preset and applies the allowed favorite instead.
    assert_eq!(b.exec("quickLauncher.apply", json!({"query": ""})).unwrap()["name"], "Gaussian Blur");
    assert!(b.exec("app.quickLauncher", json!({"favorite": 0})).is_err(), "the outside favorite is hidden/refused");
    assert_eq!(b.exec("app.quickLauncher", json!({"favorite": 1})).unwrap(), Value::Null, "an allowed favorite still applies");
    // Search hides the host preset outside the roots, and it cannot be bound to a favorite or
    // given a shortcut a person could later trigger.
    let search = b.exec("quickLauncher.search", json!({"query": ""})).unwrap();
    let hits = search["hits"].as_array().cloned().unwrap_or_default();
    assert!(!hits.is_empty() && hits.iter().all(|hit| hit["target"]["type"] != "userPreset"), "{search}");
    let settings = b.exec("quickLauncher.settings", json!({})).unwrap();
    assert_eq!(settings["favorites"].as_array().map(Vec::len), Some(1), "settings hide the outside favorite: {settings}");
    assert_eq!(settings["favorites"][0]["index"], 1, "remaining favorites keep their index: {settings}");
    assert!(settings["settings"]["favorites"].as_array().is_none_or(|f| f.iter().all(|f| f["target"]["type"] != "userPreset")), "{settings}");
    for (id, params) in [
        ("quickLauncher.apply", json!({"query": "outside"})),
        ("quickLauncher.favorite", json!({"query": "outside", "value": true})),
        ("quickLauncher.setFavoriteShortcut", json!({"index": 0, "keys": "Alt+Shift+8"})),
        ("quickLauncher.setFavoriteShortcut", json!({"index": 0, "keys": ""})),
    ] {
        let err = b.exec(id, params).unwrap_err().to_string();
        assert!(!err.contains("../outside.ecpreset"), "{id} must not disclose the preset path: {err}");
    }
    assert!(
        b.exec("quickLauncher.favorite", json!({"target": {"type": "userPreset", "id": "../outside.ecpreset"}})).is_err(),
        "an explicit relative favorite target is refused too"
    );
    assert!(
        b.exec("quickLauncher.favorite", json!({"userPreset": "../outside.ecpreset", "value": true})).is_err(),
        "the named relative userPreset favorite selector is refused too"
    );
    assert!(b.exec("quickLauncher.setSettings", json!({"reset": true})).is_err(), "a confined reset can't remove hidden favorites");
    // A favorite wins over a competing query: only the checked favorite target is applied.
    assert_eq!(b.exec("quickLauncher.apply", json!({"favorite": 1, "query": "outside"})).unwrap()["name"], "Gaussian Blur");
    // Client visibility filtering runs before the requested result limit.
    let limited = b.exec("quickLauncher.search", json!({"query": "", "limit": 1})).unwrap();
    assert_eq!(limited["hits"].as_array().map(Vec::len), Some(1), "{limited}");
    assert_eq!(limited["hits"][0]["target"]["type"], "effect", "{limited}");
    // setSettings returns the same filtered settings shape as settings.
    let set = b.exec("quickLauncher.setSettings", json!({})).unwrap();
    assert!(set["settings"]["favorites"].as_array().is_none_or(|f| f.iter().all(|f| f["target"]["type"] != "userPreset")), "{set}");
    // Nested batch steps get the same authorization and response filtering.
    assert!(
        b.exec("engine.batch", json!({"steps": [{"command": "quickLauncher.setFavoriteShortcut", "params": {"index": 0, "keys": "Alt+Shift+8"}}]})).is_err(),
        "a batch can't bind a shortcut to a preset outside the roots"
    );
    assert!(
        b.exec("engine.batch", json!({"steps": [{"command": "quickLauncher.favorite", "params": {"query": "outside", "value": true}}]})).is_err(),
        "a batch can't favorite a preset outside the roots"
    );
    // A $N favorite index resolves at the step's execution boundary against the filtered settings.
    let resolved = b
        .exec(
            "engine.batch",
            json!({"steps": [
                {"command": "quickLauncher.settings"},
                {"command": "quickLauncher.apply", "params": {"favorite": "$1.favorites.0.index"}}
            ]}),
        )
        .unwrap();
    assert_eq!(resolved["results"][1]["name"], "Gaussian Blur", "{resolved}");
    let batch = b
        .exec(
            "engine.batch",
            json!({"steps": [
                {"command": "quickLauncher.apply", "params": {"favorite": 1, "query": "outside"}},
                {"command": "quickLauncher.search", "params": {"query": "", "limit": 1}},
                {"command": "quickLauncher.settings"}
            ]}),
        )
        .unwrap();
    assert_eq!(batch["results"][0]["name"], "Gaussian Blur", "{batch}");
    assert_eq!(batch["results"][1]["hits"].as_array().map(Vec::len), Some(1), "{batch}");
    assert_eq!(batch["results"][1]["hits"][0]["target"]["type"], "effect", "{batch}");
    assert_eq!(batch["results"][2]["favorites"].as_array().map(Vec::len), Some(1), "{batch}");
    // Ordinary favorites and queries still resolve and apply inside the roots.
    assert_eq!(b.exec("quickLauncher.apply", json!({"favorite": 1})).unwrap()["name"], "Gaussian Blur");
    assert_eq!(b.exec("quickLauncher.apply", json!({"query": "gaussian blur"})).unwrap()["name"], "Gaussian Blur");
    assert_eq!(b.exec("quickLauncher.favorite", json!({"query": "gaussian blur", "value": true})).unwrap()["favorite"], true);
}

#[test]
fn confined_headless_batch_resolves_launcher_selectors_at_execution() {
    use crate::confine::Confinement;
    use effectcraft_engine::launcher::{Favorite, Target};
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    std::fs::create_dir(&root).unwrap();
    let mut b = Backend::headless(Session::default());
    let solid = b
        .with_session(|s| {
            s.execute("comp.new", json!({"name": "Main", "width": 64, "height": 36})).unwrap();
            s.execute("layer.newSolid", json!({"name": "Box", "color": "#ff0000"})).unwrap()["layer"].as_u64().unwrap()
        })
        .unwrap();
    b.confine(Confinement::new(std::slice::from_ref(&root), &[]).unwrap());
    // No layer is selected before the batch: the selection step runs first, then the query
    // resolves against that step's state (not the pre-batch selection).
    let r = b
        .exec(
            "engine.batch",
            json!({"steps": [
                {"command": "layer.select", "params": {"layers": [solid]}},
                {"command": "quickLauncher.apply", "params": {"query": "gaussian blur"}}
            ]}),
        )
        .unwrap();
    assert_eq!(r["results"][1]["name"], "Gaussian Blur", "{r}");
    // An earlier favorite removal shifts the outside preset to index 0: the shortcut assignment
    // is authorized against the favorite actually at that index when the step runs.
    b.with_session(|s| {
        s.launcher.favorites.clear();
        s.launcher.favorites.push(Favorite { target: Target::Effect("ec.blur.gaussian".into()), shortcut: String::new() });
        s.launcher.favorites.push(Favorite { target: Target::UserPreset("../outside.ecpreset".into()), shortcut: String::new() });
    })
    .unwrap();
    let err = b
        .exec(
            "engine.batch",
            json!({"steps": [
                {"command": "quickLauncher.favorite", "params": {"effect": "ec.blur.gaussian", "value": false}},
                {"command": "quickLauncher.setFavoriteShortcut", "params": {"index": 0, "keys": "Alt+Shift+8"}}
            ]}),
        )
        .unwrap_err()
        .to_string();
    assert!(!err.contains("outside.ecpreset"), "the preset path is not disclosed: {err}");
    // A settings change earlier in the batch sets the search limit in effect at the search step.
    let r = b
        .exec(
            "engine.batch",
            json!({"steps": [
                {"command": "quickLauncher.setSettings", "params": {"maxResults": 5}},
                {"command": "quickLauncher.search", "params": {"query": "color"}}
            ]}),
        )
        .unwrap();
    let hits = r["results"][1]["hits"].as_array().cloned().unwrap_or_default();
    assert!(!hits.is_empty() && hits.len() <= 5, "the search uses the new maxResults: {r}");
    // A favorite reference (not just a numeric literal) is refused for app.quickLauncher in a batch.
    assert!(
        b.exec(
            "engine.batch",
            json!({"steps": [
                {"command": "quickLauncher.settings"},
                {"command": "app.quickLauncher", "params": {"favorite": "$1.favorites.0.index"}}
            ]})
        )
        .is_err(),
        "a referenced favorite can't bypass the batch refusal"
    );
    // Gallery deletion is an irreversible disk effect an atomic rollback cannot undo.
    assert!(
        b.exec("engine.batch", json!({"steps": [{"command": "quickLauncher.deleteCaptures", "params": {"name": "x.png"}}]})).is_err(),
        "gallery deletion can't run in a batch"
    );
    // A bad reference error must not format the intermediate result (which could hold preset paths).
    let err = b
        .exec(
            "engine.batch",
            json!({"steps": [
                {"command": "quickLauncher.setSettings", "params": {}},
                {"command": "quickLauncher.apply", "params": {"favorite": "$1.settings.favorites.999999"}}
            ]}),
        )
        .unwrap_err()
        .to_string();
    assert!(!err.contains("outside.ecpreset"), "the reference error discloses no preset path: {err}");
    // setSettings also filters favorites at the engine gate before batch substitution can read them.
    let err = b
        .exec(
            "engine.batch",
            json!({"steps": [
                {"command": "quickLauncher.setSettings", "params": {}},
                {"command": "quickLauncher.setActivation", "params": {"keys": "$1.settings.favorites.0.target.id"}}
            ]}),
        )
        .unwrap_err()
        .to_string();
    assert!(!err.contains("outside.ecpreset"), "intermediate setSettings output discloses no preset path: {err}");
    // The engine result itself must not name the hidden preset at any favorites index.
    b.with_session(|s| {
        let v = s.execute("quickLauncher.setSettings", json!({})).unwrap();
        assert!(!v.to_string().contains("outside.ecpreset"), "setSettings discloses no hidden preset path: {v}");
    })
    .unwrap();
}

#[test]
fn confined_bridge_search_filters_before_offset_and_preserves_candidates() {
    use crate::confine::Confinement;
    use effectcraft_engine::launcher::{Favorite, Target};
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    std::fs::create_dir(&root).unwrap();
    let mut session = Session::default();
    session.execute("comp.new", json!({"name": "Main", "width": 64, "height": 36})).unwrap();
    let solid = session.execute("layer.newSolid", json!({"name": "Box", "color": "#ff0000"})).unwrap()["layer"].as_u64().unwrap();
    session.execute("layer.select", json!({"layers": [solid]})).unwrap();
    session.launcher.favorites = vec![
        Favorite { target: Target::UserPreset("../outside.ecpreset".into()), shortcut: String::new() },
        Favorite { target: Target::Effect("ec.blur.gaussian".into()), shortcut: String::new() },
        Favorite { target: Target::Effect("ec.blur.fastbox".into()), shortcut: String::new() },
    ];
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut out = stream.try_clone().unwrap();
        for line in BufReader::new(stream).lines() {
            let msg: Value = serde_json::from_str(&line.unwrap()).unwrap();
            let p = &msg["params"];
            let reply = if msg["method"] == "engine.execute" {
                match session.execute(p["command"].as_str().unwrap(), p["params"].clone()) {
                    Ok(v) => json!({"ok": true, "result": v}),
                    Err(e) => json!({"ok": false, "error": e.to_string()}),
                }
            } else {
                json!({"ok": true, "result": null})
            };
            let mut reply = reply;
            reply["id"] = msg["id"].clone();
            writeln!(out, "{reply}").unwrap();
        }
    });
    let mut b = Backend::bridge(&port.to_string(), crate::SignIn::None).unwrap();
    b.confine(Confinement::new(std::slice::from_ref(&root), &[]).unwrap());
    // The desktop sees the outside favorite first; the client filters it before applying offset.
    let first = b.exec("quickLauncher.search", json!({"query": "", "limit": 1})).unwrap();
    assert_eq!(first["hits"][0]["target"]["id"], "ec.blur.gaussian", "{first}");
    let second = b.exec("quickLauncher.search", json!({"query": "", "limit": 1, "offset": 1})).unwrap();
    assert_eq!(second["hits"][0]["target"]["id"], "ec.blur.fastbox", "offset applies to visible hits: {second}");
    assert_eq!(second["candidates"].as_array().map(Vec::len), Some(1), "offset-only requests preserve filtered candidates: {second}");
    assert!(second["candidates"][0]["target"]["id"] != "../outside.ecpreset", "{second}");
    let wide = b.exec("quickLauncher.search", json!({"query": "", "limit": 1, "candidateLimit": 3})).unwrap();
    assert_eq!(wide["hits"].as_array().map(Vec::len), Some(1), "{wide}");
    let candidates = wide["candidates"].as_array().cloned().unwrap_or_default();
    assert_eq!(candidates.len(), 2, "only the two visible favorites remain: {wide}");
    assert!(candidates.iter().all(|c| c["target"]["id"] != "../outside.ecpreset"), "{wide}");
    // A malformed primary selector must not let the engine fall back to the favorite alias
    // without this client's check, and a confined reset can't wipe hidden favorites.
    assert!(
        b.exec("quickLauncher.setFavoriteShortcut", json!({"index": "bad", "favorite": 0, "keys": ""})).is_err(),
        "the alias selector clear is still authorized against the client's roots"
    );
    assert!(b.exec("quickLauncher.setSettings", json!({"reset": true})).is_err(), "bridge reset is refused while confined");
    assert!(b.exec("quickLauncher.favorite", json!({"userPreset": "../outside.ecpreset", "value": true})).is_err());
}

#[test]
fn closing_the_input_of_a_paused_render_stops_the_worker() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("paused.mp4");
    let (tx, rx) = std::sync::mpsc::channel();
    let (in_r, mut in_w) = std::io::pipe().unwrap();
    let (out_r, out_w) = std::io::pipe().unwrap();
    let server = std::thread::spawn(move || {
        let session = Session { exporter: Some(std::sync::Arc::new(SlowExporter { steps: 3, gate: Some(std::sync::Mutex::new(rx)) })), ..Default::default() };
        McpServer::new(Backend::headless(session)).serve(BufReader::new(in_r), out_w).unwrap();
    });
    let mut lines = BufReader::new(out_r).lines();
    let mut next = || -> Value { serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap() };
    for (id, command, params) in [
        (1, "comp.new", json!({"width":16,"height":16})),
        (2, "renderQueue.add", json!({"output":path})),
        (3, "renderQueue.render", json!({})),
        (4, "renderQueue.pause", json!({})),
    ] {
        let call = json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":"command_run","arguments":{"id":command,"params":params}}});
        writeln!(in_w, "{call}").unwrap();
        if id != 3 {
            let reply = next();
            assert_eq!(reply["id"], id, "{reply}");
            assert_eq!(reply["result"]["isError"], false, "{reply}");
        }
    }
    drop(in_w);
    // The worker can pause either before opening the file or at a callback.
    let _ = tx.send(());
    let reply = next();
    assert_eq!(reply["id"], 3);
    assert!(reply.to_string().contains("UserStopped"), "{reply}");
    assert!(!path.exists());
    server.join().unwrap();
}
