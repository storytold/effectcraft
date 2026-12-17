//! Plain `effectcraft-cli mcp` ([`crate::agents::live`]): the open window while agents may use it,
//! found through the connection file the window publishes; otherwise a session without a window.
//! The window here is a fake that authenticates like the framework's control server
//! (`craft_automation::security::ServerHandshake`) and records the methods it was sent.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use craft_automation::security::{AuthStep, ServerHandshake, generate_token};
use craft_control::agents::{Connection, TOKEN_FILE, WhenAppClosed, write_connection};
use serde_json::{Value, json};

use crate::agents::{LiveConfig, connect_window, live, read_agents, read_consent, write_settings};
use crate::{Backend, McpServer, Session};

fn temp(tag: &str) -> PathBuf {
    static N: AtomicUsize = AtomicUsize::new(0);
    let d = std::env::temp_dir().join(format!("effectcraft-agents-{tag}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// A window holding `token` on a loopback port: the methods it ran after authentication.
fn fake_window(token: String) -> (u16, Arc<Mutex<Vec<String>>>) {
    fake_window_with(token, None)
}

/// [`fake_window`], answering `agent.folders` with `folders` when given.
fn fake_window_with(token: String, folders: Option<Value>) -> (u16, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(vec![]));
    let log = seen.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let (token, log, folders) = (token.clone(), log.clone(), folders.clone());
            std::thread::spawn(move || {
                let mut out = stream.try_clone().unwrap();
                let mut handshake = ServerHandshake::new();
                let mut authenticated = false;
                for line in BufReader::new(stream).lines().map_while(Result::ok) {
                    if !authenticated {
                        let (reply, step) = handshake.reply(&line, &token);
                        writeln!(out, "{reply}").unwrap();
                        match step {
                            AuthStep::Authenticated => authenticated = true,
                            AuthStep::Challenged => {}
                            AuthStep::Rejected => return,
                        }
                        continue;
                    }
                    let req: Value = serde_json::from_str(&line).unwrap();
                    let method = req["method"].as_str().unwrap_or_default().to_string();
                    log.lock().unwrap().push(method.clone());
                    let result = match &folders {
                        Some(answer) if method == crate::agents::FOLDERS_METHOD => answer.clone(),
                        _ => json!({"from": "window", "method": method}),
                    };
                    writeln!(out, "{}", json!({"id": req["id"], "ok": true, "result": result})).unwrap();
                }
            });
        }
    });
    (port, seen)
}

/// Publishes a window on `port` in `dir` as the app does, its token file holding `token`.
fn publish(dir: &Path, port: u16, token: &str) {
    std::fs::write(dir.join(TOKEN_FILE), token).unwrap();
    // Owner-only, as the app writes it: the client refuses a token others can read.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir.join(TOKEN_FILE), std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    write_connection(dir, &Connection::new(port, dir.join(TOKEN_FILE), "EffectCraft test")).unwrap();
}

fn config(dir: &Path, allowed: fn(bool) -> bool) -> LiveConfig {
    let mut cfg = LiveConfig::new(dir.to_path_buf(), Box::new(|| Ok(Backend::headless(Session::default()))));
    cfg.allowed = allowed;
    cfg.default_folder = Some(dir.join("Agents").join("EffectCraft"));
    cfg
}

fn allowed(_: bool) -> bool {
    true
}

fn not_allowed(_: bool) -> bool {
    false
}

#[test]
fn without_the_switch_the_session_runs_headless_with_only_the_commands_folders() {
    let dir = temp("off");
    let mut b = live(config(&dir, not_allowed)).unwrap();
    b.exec("comp.new", json!({"name": "Here"})).unwrap();
    assert_eq!(b.exec("comp.info", json!({})).unwrap()["name"], "Here", "the comp is in this process's session");
    // Without roots it reaches no file, as every Craft app's `mcp`: nothing is saved.
    assert_ne!(b.agent_folders().unwrap()["unrestricted"], true);
    let nowhere = dir.join("nowhere.ecproj");
    let e = b.exec("file.saveAs", json!({"path": nowhere.to_string_lossy()})).unwrap_err().to_string();
    assert!(e.contains("outside the automation roots"), "{e}");
    assert!(!nowhere.exists());
    // The command's folders confine it; the app's agent folder isn't used without the switch.
    let roots = temp("off-roots");
    let mut cfg = config(&dir, not_allowed);
    cfg.read_roots = vec![roots.clone()];
    cfg.write_root = Some(roots.clone());
    let mut b = live(cfg).unwrap();
    let folders = b.agent_folders().unwrap();
    assert_eq!(folders["write_folder"].as_str().map(PathBuf::from), Some(roots.canonicalize().unwrap()), "{folders}");
    assert!(!dir.join("Agents").exists(), "the default agent folder was made for a session that doesn't use it");
}

#[test]
fn with_the_switch_on_calls_reach_the_open_window() {
    let dir = temp("on");
    let token = generate_token().unwrap();
    let (port, seen) = fake_window(token.clone());
    publish(&dir, port, &token);
    let mut b = live(config(&dir, allowed)).unwrap();
    let r = b.exec("project.summary", json!({})).unwrap();
    assert_eq!(r["from"], "window", "{r}");
    assert_eq!(b.agent_folders().unwrap()["method"], crate::agents::FOLDERS_METHOD, "the window answers agent_folders");
    assert_eq!(*seen.lock().unwrap(), ["engine.execute", crate::agents::FOLDERS_METHOD]);
    // Every tool is listed, the window's included.
    let mut server = McpServer::new(live(config(&dir, allowed)).unwrap());
    let line = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}).to_string();
    let tools: Value = serde_json::from_str(&server.handle_line(&line).unwrap()).unwrap();
    let names: Vec<&str> = tools["result"]["tools"].as_array().unwrap().iter().filter_map(|t| t["name"].as_str()).collect();
    assert!(names.contains(&"screenshot") && names.contains(&"agent_folders"), "{names:?}");
}

#[test]
fn a_listener_that_cannot_prove_it_holds_the_token_gets_nothing() {
    let dir = temp("token");
    let (port, seen) = fake_window(generate_token().unwrap());
    // The token file names another token than the listener holds (a program on a stale port).
    publish(&dir, port, &generate_token().unwrap());
    let mut b = live(config(&dir, allowed)).unwrap();
    let e = b.exec("project.summary", json!({})).unwrap_err().to_string();
    assert!(e.contains("could not prove"), "{e}");
    assert!(seen.lock().unwrap().is_empty(), "a request reached a listener without the token: {:?}", seen.lock().unwrap());
}

#[test]
fn a_closed_app_follows_the_closed_app_choice() {
    let dir = temp("closed");
    // A connection file a crashed window left behind: nothing listens on its port.
    let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    publish(&dir, port, &generate_token().unwrap());
    let mut cfg = config(&dir, allowed);
    cfg.when_closed = Some(WhenAppClosed::Error);
    let e = live(cfg).unwrap().exec("project.summary", json!({})).unwrap_err().to_string();
    assert!(e.contains("isn't running"), "{e}");
    // Headless: the agent folder, created when used; nothing outside it is written.
    let mut cfg = config(&dir, allowed);
    cfg.when_closed = Some(WhenAppClosed::Headless);
    let mut b = live(cfg).unwrap();
    let folders = b.agent_folders().unwrap();
    let agent = dir.join("Agents").join("EffectCraft").canonicalize().unwrap();
    assert_eq!(folders["write_folder"].as_str().map(PathBuf::from), Some(agent.clone()), "{folders}");
    let outside = temp("closed-outside").join("out.ecproj");
    let e = b.exec("file.saveAs", json!({"path": outside.to_string_lossy()})).unwrap_err().to_string();
    assert!(e.contains("outside the automation roots"), "{e}");
    assert!(!outside.exists());
    b.exec("file.saveAs", json!({"path": agent.join("in.ecproj").to_string_lossy()})).unwrap();
    assert!(agent.join("in.ecproj").exists());
    // A tool that needs the window says there is none.
    let e = b.control("ui.inspect", json!({})).unwrap_err().to_string();
    assert!(e.contains("needs the open EffectCraft window"), "{e}");
}

#[test]
fn the_commands_folders_bind_calls_to_the_window_too() {
    let dir = temp("roots");
    let token = generate_token().unwrap();
    let (port, seen) = fake_window(token.clone());
    publish(&dir, port, &token);
    let roots = temp("roots-own");
    let mut cfg = config(&dir, allowed);
    cfg.read_roots = vec![roots.clone()];
    cfg.write_root = Some(roots.clone());
    let mut b = live(cfg).unwrap();
    let outside = temp("roots-outside").join("out.ecproj");
    let e = b.exec("file.saveAs", json!({"path": outside.to_string_lossy()})).unwrap_err().to_string();
    assert!(e.contains("outside the automation roots"), "{e}");
    assert!(seen.lock().unwrap().is_empty(), "the save outside the command's folders reached the window");
    let inside = roots.canonicalize().unwrap().join("in.ecproj");
    assert_eq!(b.exec("file.saveAs", json!({"path": inside.to_string_lossy()})).unwrap()["from"], "window");
    // Tools that pass the command checks are refused, as in every confined session.
    for (tool, args) in
        [("control", json!({"method": "render.frame", "params": {"path": outside.to_string_lossy(), "write": true}})), ("ui_click", json!({"x": 1, "y": 1}))]
    {
        let e = crate::tools::run(&mut b, tool, &args).err().map(|e| e.to_string()).unwrap_or_default();
        assert!(e.contains("not available while file access is confined"), "{tool}: {e}");
    }
    // A screenshot file outside the command's write folder is refused before the window sees it.
    let shot = outside.with_extension("png");
    let e = crate::tools::run(&mut b, "screenshot", &json!({"path": shot.to_string_lossy()})).err().map(|e| e.to_string()).unwrap_or_default();
    assert!(e.contains("outside the automation roots"), "{e}");
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 1, "only the save inside reached the window: {seen:?}");
}

#[test]
fn a_command_that_gives_only_a_read_folder_gets_no_write_folder_when_headless() {
    let dir = temp("partial");
    let roots = temp("partial-read");
    let mut cfg = config(&dir, allowed);
    cfg.when_closed = Some(WhenAppClosed::Headless);
    cfg.read_roots = vec![roots.clone()];
    let mut b = live(cfg).unwrap();
    let agent = dir.join("Agents").join("EffectCraft");
    std::fs::create_dir_all(&agent).unwrap();
    let target = agent.canonicalize().unwrap().join("out.ecproj");
    let e = b.exec("file.saveAs", json!({"path": target.to_string_lossy()})).unwrap_err().to_string();
    assert!(e.contains("outside the automation roots"), "{e}");
    assert!(!target.exists(), "the app's agent folder widened a command that gave no write folder");
}

#[test]
fn a_handshake_reply_without_an_end_is_not_read_forever() {
    let dir = temp("endless");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    // Every connection (the lookup probes the port first) gets far more than any handshake reply,
    // and never a line end.
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            std::thread::spawn(move || {
                let chunk = vec![b'x'; 16 * 1024];
                for _ in 0..64 {
                    if stream.write_all(&chunk).is_err() {
                        return;
                    }
                }
            });
        }
    });
    publish(&dir, port, &generate_token().unwrap());
    let e = live(config(&dir, allowed)).unwrap().exec("project.summary", json!({})).unwrap_err().to_string();
    assert!(e.contains("longer than"), "{e}");
}

/// Plain `mcp` routed to a headless session runs a blocking render as a long job (progress,
/// other requests answered meanwhile, cancellation), as `mcp` without a window always did.
#[test]
fn a_render_in_the_live_headless_session_is_a_long_job() {
    let dir = temp("long");
    let mut server = McpServer::new(live(config(&dir, not_allowed)).unwrap());
    let msg = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "command_run", "arguments": {"id": "renderQueue.render"}}});
    assert!(crate::long_job::long_call(&mut server, &msg).is_some());
}

/// The window's folders, narrowed to the command's: only what both allow is named.
#[test]
fn the_window_names_only_folders_the_commands_folders_allow() {
    let (own, other) = (temp("narrow-own"), temp("narrow-other"));
    let inside = own.join("sub");
    std::fs::create_dir_all(&inside).unwrap();
    let own = own.canonicalize().unwrap();
    let confinement = crate::confine::Confinement::new(std::slice::from_ref(&own), std::slice::from_ref(&own)).unwrap();
    let window = json!({"read_folder": other.to_string_lossy(), "write_folder": own.join("sub").to_string_lossy()});
    let narrowed = crate::backend::narrow_folders(window, &confinement);
    assert!(narrowed["read_folder"].is_null(), "{narrowed}");
    assert_eq!(narrowed["write_folder"].as_str().map(PathBuf::from), Some(own.join("sub")), "{narrowed}");
    // A command folder inside the window's takes its place.
    let window = json!({"read_folder": own.parent().unwrap().to_string_lossy(), "write_folder": null});
    let narrowed = crate::backend::narrow_folders(window, &confinement);
    assert_eq!(narrowed["read_folder"].as_str().map(PathBuf::from), Some(own.clone()), "{narrowed}");
    // A session with only a write folder reads there too, and says so.
    let write_only = crate::confine::Confinement::new(&[], std::slice::from_ref(&own)).unwrap();
    let answer = crate::agents::folders_answer(Some(&write_only));
    assert_eq!(answer["read_folder"].as_str().map(PathBuf::from), Some(own), "{answer}");
}

/// `file.revert` reads the open project's file again, and `file.save` with an array path writes
/// the open project's file: both are checked against the folders like a path the agent gives.
#[test]
fn revert_and_save_without_a_path_string_check_the_open_projects_file() {
    use crate::confine::{Confinement, Lookup};
    let (root, outside) = (temp("revert-root"), temp("revert-outside"));
    let c = Confinement::new(std::slice::from_ref(&root), std::slice::from_ref(&root)).unwrap();
    let away = json!({"path": outside.join("p.ecproj").to_string_lossy()});
    let lookups = c.check_command("file.revert", &json!({})).unwrap();
    assert!(matches!(lookups[..], [Lookup::ProjectRead]), "revert looked up nothing");
    assert!(c.check_lookup(&Lookup::ProjectRead, &away).is_err(), "revert of a project outside the folders was allowed");
    assert!(c.check_lookup(&Lookup::ProjectRead, &json!({"path": root.join("p.ecproj").to_string_lossy()})).is_ok());
    let lookups = c.check_command("file.save", &json!({"path": []})).unwrap();
    assert!(matches!(lookups[..], [Lookup::ProjectFile]), "save with an array path skipped the open project's file");
}

/// The settings folder of [`the_bridge_reads_the_control_token_the_app_keeps_for_its_port`].
static CONTROL_SETTINGS: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// `--bridge PORT` (#2122): the client reads the token the app keeps for that port, again on
/// every connection, and without one it says what to do instead of sending anything.
#[test]
fn the_bridge_reads_the_control_token_the_app_keeps_for_its_port() {
    let settings = CONTROL_SETTINGS.get_or_init(|| temp("control-token"));
    // No `EFFECTCRAFT_CONTROL_TOKEN` from the machine running the tests.
    let app = craft_control::auth::App { env: |_| None, ..crate::control_token::app(|| CONTROL_SETTINGS.get().cloned(), true) };
    let token = generate_token().unwrap();
    let (port, seen) = fake_window(token.clone());
    let mut b = Backend::bridge(&port.to_string(), crate::SignIn::Control(app)).unwrap();
    let e = b.control("ui.inspect", json!({})).unwrap_err().to_string();
    assert!(e.contains("no control token for port"), "{e}");
    let file = app.token_path(port).unwrap();
    assert!(file.starts_with(settings), "{}", file.display());
    app.write_token_file(&file, &token).unwrap();
    assert_eq!(b.control("ui.inspect", json!({})).unwrap()["from"], "window");
    // A file a later launch replaced holds another token: the app proves nothing, and the
    // reply names the file.
    let (port, seen_stale) = fake_window(generate_token().unwrap());
    let stale = app.token_path(port).unwrap();
    app.write_token_file(&stale, &token).unwrap();
    let mut b = Backend::bridge(&port.to_string(), crate::SignIn::Control(app)).unwrap();
    let e = b.control("ui.inspect", json!({})).unwrap_err().to_string();
    assert!(e.contains("could not prove it holds"), "{e}");
    assert!(seen_stale.lock().unwrap().is_empty());
    assert_eq!(*seen.lock().unwrap(), ["ui.inspect"]);
}

/// EffectCraft's own consent is on only when `connectAgents` is saved as `true`: settings saved
/// before the key existed, a usable Control Port among them, read as off, and saving the consent
/// keeps the other settings.
#[test]
fn only_a_saved_true_turns_on_the_apps_own_consent() {
    let dir = temp("consent");
    assert!(!read_consent(&dir), "no settings file");
    std::fs::write(dir.join(crate::agents::SETTINGS_FILE), r#"{"controlPort": 9877}"#).unwrap();
    let (consent, settings) = read_agents(&dir);
    assert!(!consent && !read_consent(&dir), "a saved Control Port alone turned the consent on");
    assert_eq!(settings.control_port, 9877);
    std::fs::write(dir.join(crate::agents::SETTINGS_FILE), r#"{"controlPort": 9877, "connectAgents": "yes"}"#).unwrap();
    assert!(!read_consent(&dir), "a value other than true turned the consent on");
    write_settings(&dir, &settings, true).unwrap();
    let (consent, saved) = read_agents(&dir);
    assert!(consent && read_consent(&dir), "a saved true reads as off");
    assert_eq!(saved, settings, "saving the consent changed the other settings");
}

/// `mcp --connect PORT` runs in the window that takes agents on that port, inside the folders the
/// window keeps agents to, and refuses a port no window takes agents on and an app that keeps
/// agents inside no folders (`effectcraft --control PORT`).
#[test]
fn connect_runs_in_the_windows_agent_folders_or_refuses() {
    let dir = temp("connect");
    let agents = temp("connect-agents");
    let token = generate_token().unwrap();
    let kept = json!({"read_folder": agents, "write_folder": agents});
    let (port, seen) = fake_window_with(token.clone(), Some(kept.clone()));
    // No window yet.
    let e = connect_window(&dir, port, None).err().expect("served with no window taking agents").to_string();
    assert!(e.contains("no EffectCraft window takes agents"), "{e}");
    publish(&dir, port, &token);
    let mut b = connect_window(&dir, port, None).unwrap();
    assert_eq!(b.exec("project.summary", json!({})).unwrap()["from"], "window");
    assert_eq!(b.agent_folders().unwrap(), kept, "the window's agent folders bind the session");
    assert_eq!(seen.lock().unwrap().first().map(String::as_str), Some(crate::agents::FOLDERS_METHOD), "asked for the folders before serving");
    // The command's roots bind it too: a file outside them is refused here, before the window.
    let roots = crate::confine::Confinement::new(std::slice::from_ref(&agents), std::slice::from_ref(&agents)).unwrap();
    let mut b = connect_window(&dir, port, Some(roots)).unwrap();
    let outside = dir.join("outside.ecproj");
    let e = b.exec("file.saveAs", json!({"path": outside.to_string_lossy()})).unwrap_err().to_string();
    assert!(e.contains("outside the automation roots"), "{e}");
    // Another port than the window's.
    let e = connect_window(&dir, port.wrapping_add(1), None).err().expect("used a port the window doesn't take agents on").to_string();
    assert!(e.contains(&format!("takes agents on port {port}, not")), "{e}");
    // An app that keeps agents inside no folders.
    let open = temp("connect-open");
    let (open_port, _) = fake_window_with(token.clone(), Some(json!({"read_folder": null, "write_folder": null, "unrestricted": true})));
    publish(&open, open_port, &token);
    let e = connect_window(&open, open_port, None).err().expect("served an app that keeps agents inside no folders").to_string();
    assert!(e.contains("keeps agents inside no folders"), "{e}");
}
