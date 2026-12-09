//! The session reaches the places that need it. A `before` gate makes host calls, a nested
//! `cmd.execute` shows as `Origin::Plugin`, and a native dynamic command gets the real session.

use std::sync::{Arc, Mutex};

use crate::common::guest::{MADE, command_package, gate_package};
use crate::common::{EDIT, PIXELS, install, pixels_package, rig_frozen};
use craft_command::{Call, DynCommand, Enablement, Interceptor, Interest, Origin, Owner, Verdict, Visibility};
use effectcraft_engine::{EngineError, Session};
use serde_json::{Value, json};

fn made(session: &Session) -> bool {
    session.project.find_by_name(MADE).is_some()
}

#[test]
fn a_before_gate_reaches_the_session_for_its_host_calls() {
    let (mut session, host, _comp) = rig_frozen();
    install(&host, &gate_package(&["comp.new"]));
    assert!(!made(&session));

    // The gate runs `cmd.execute comp.new` from inside `Hooks::before`. It used to get the busy
    // error, because only a command body could reach the session.
    session.execute("comp.new", json!({"name": "the user's comp", "width": 64, "height": 36, "duration": 1})).expect("the command runs");

    assert!(made(&session), "the gate's cmd.execute reached the session");
    assert!(session.project.find_by_name("the user's comp").is_some(), "the user's own command still ran");
}

struct Record {
    interest: Interest,
    seen: Arc<Mutex<Vec<(String, Origin)>>>,
}

impl Interceptor<Session> for Record {
    fn interest(&self) -> &Interest {
        &self.interest
    }

    fn before(&self, _session: &mut Session, call: &Call) -> Verdict {
        self.seen.lock().unwrap().push((call.id.to_string(), call.origin));
        Verdict::Pass
    }
}

#[test]
fn a_nested_cmd_execute_reaches_the_gates_as_origin_plugin() {
    let (mut session, host, _comp) = rig_frozen();
    install(&host, &command_package());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let owner = Owner { plugin_id: Arc::from("test.recorder"), generation: 1 };
    session.hooks.register(&owner, Arc::new(Record { interest: Interest { globs: vec!["*".into()], priority: 0 }, seen: Arc::clone(&seen) }));

    session.execute(&format!("plugin.{EDIT}.make"), json!({})).expect("the plug-in command runs");

    let seen = seen.lock().unwrap().clone();
    assert_eq!(
        seen,
        vec![(format!("plugin.{EDIT}.make"), Origin::Execute), ("comp.new".to_string(), Origin::Plugin)],
        "the user's call is Execute and the plug-in's nested call is Plugin"
    );
    assert!(made(&session));
}

#[test]
fn a_native_dynamic_command_gets_the_real_session_with_the_plugin_host_running() {
    let (mut session, _host, _comp) = rig_frozen();
    let probe = DynCommand::<Session, EngineError> {
        id: Arc::from("plugin.test.native.probe"),
        label: Arc::from("Probe"),
        params: Arc::from("{}"),
        shortcut: None,
        menu: Arc::from(Vec::new()),
        owner: Owner { plugin_id: Arc::from("test.native"), generation: 1 },
        enablement: Enablement::Always,
        visibility: Visibility { menu: false, palette: true, shortcut: false },
        journal: false,
        run: Arc::new(|session: &mut Session, _params: &Value| Ok(json!({ "has_link_comp": session.project.find_by_name("Link Comp").is_some() }))),
    };
    session.registry.register(probe).expect("registered");
    let answer = session.execute("plugin.test.native.probe", json!({})).expect("probe");
    assert_eq!(answer["has_link_comp"], json!(true), "the body saw the open project, not an idle spare");
}

/// `execute_command` turns away a host id only at the top. `file.runScript` with inline steps (and
/// `engine.batch`) run their steps as ordinary commands, so a plug-in that nests a host command in
/// one must be refused by the host command.
#[test]
fn a_plugin_cannot_reach_a_host_command_through_a_nested_command() {
    let _registry = crate::common::effect_registry();
    let (mut session, host, _comp) = rig_frozen();
    install(&host, &pixels_package());
    let installed = |host: &effectcraft_plugins::PluginHost| host.manager.list().iter().any(|id| id == PIXELS);
    assert!(installed(&host));

    let nested = json!({"steps": [{"command": "plugin.app.effectcraft.remove", "params": {"id": PIXELS}}]});
    let asked = host.bridge.scoped(&mut session, || host.bridge.execute("file.runScript", &nested));
    assert!(asked.is_err(), "the nested host command ran: {asked:?}");
    assert!(installed(&host), "the plug-in was removed by a plug-in");
    assert!(!effectcraft_plugins::bridge::Bridge::in_plugin_command(), "the mark ends with the call");

    // The same command from the user is not refused.
    session.execute("plugin.app.effectcraft.remove", json!({"id": PIXELS})).expect("the user removes the plug-in");
    assert!(!installed(&host));
}
