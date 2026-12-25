//! The command gate the desktop app sets while it runs an agent's request: it checks each command
//! the agent gives before it runs, not the commands that command runs in turn.
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex};

use effectcraft_engine::{CommandGate, FootageWrap, Session, replay};
use serde_json::{Value, json};

/// A gate that refuses `layer.newSolid` and records every command it was asked about.
fn gate(seen: &Arc<Mutex<Vec<String>>>) -> CommandGate {
    let seen = seen.clone();
    Arc::new(move |_: &mut Session, id: &str, _: &Value| {
        seen.lock().unwrap().push(id.to_string());
        if id == "layer.newSolid" { Err("not for agents".into()) } else { Ok(()) }
    })
}

fn layers(s: &Session) -> usize {
    s.project.comps().map(|(_, c)| c.layers.len()).sum()
}

#[test]
fn a_refused_command_does_not_run_and_the_gate_stays() {
    let seen = Arc::new(Mutex::new(vec![]));
    let mut s = Session { command_gate: Some(gate(&seen)), ..Default::default() };
    s.execute("comp.new", json!({"name": "C", "width": 32, "height": 32})).unwrap();
    let before = layers(&s);
    let refused = s.execute("layer.newSolid", json!({"name": "S"})).unwrap_err();
    assert!(refused.to_string().contains("not for agents"), "{refused}");
    assert_eq!(layers(&s), before, "the refused command changed the project");
    // Still checked on the next call.
    assert!(s.execute("layer.newSolid", json!({"name": "S"})).is_err());
    assert!(s.command_gate.is_some());
    // Without the gate the same command runs.
    s.command_gate = None;
    s.execute("layer.newSolid", json!({"name": "S"})).unwrap();
    assert!(layers(&s) > before);
}

#[test]
fn the_commands_a_command_runs_are_not_checked_again() {
    let seen = Arc::new(Mutex::new(vec![]));
    let mut s = Session { command_gate: Some(gate(&seen)), ..Default::default() };
    s.execute("engine.batch", json!({"steps": [{"command": "comp.new", "params": {"name": "C", "width": 32, "height": 32}}]})).unwrap();
    assert_eq!(*seen.lock().unwrap(), ["engine.batch"]);
    assert_eq!(s.project.comps().count(), 1);
    // A UI id that never reaches `execute` is checked through `check_gate`.
    assert!(s.check_gate("layer.newSolid", &json!({})).is_err());
    assert!(s.without_gate(|s| s.execute("layer.newSolid", json!({"name": "S"}))).is_ok());
    assert!(s.command_gate.is_some());
}

/// The app's own work (the reload of a changed project) runs as the person's: a project it opens
/// doesn't take the footage wrapper of an agent whose input waits, which comes back afterwards.
#[test]
fn work_without_the_gate_opens_projects_without_the_agents_footage_wrapper() {
    let seen = Arc::new(Mutex::new(vec![]));
    let wrapped: Arc<dyn effectcraft_engine::render::FootageSource> = Arc::new(effectcraft_engine::render::NoFootage);
    let wrapper = wrapped.clone();
    let wrap = FootageWrap { source: Arc::new(move |_| wrapper.clone()), recovery: Arc::new(|services| services) };
    let mut s = Session { command_gate: Some(gate(&seen)), agent_footage: Some(wrap), ..Default::default() };
    let own = s.footage.clone();
    s.without_gate(|s| s.execute("file.newProject", json!({}))).unwrap();
    assert!(Arc::ptr_eq(&s.footage, &own), "the app's own open took the agent's footage wrapper");
    assert!(s.agent_footage.is_some() && s.command_gate.is_some(), "the agent's scope didn't come back");
}

/// A program that catches a panic goes on with the session, so the agent's scope has to be back by
/// then: a replay reports the step that panicked and runs the next.
#[test]
fn a_panic_leaves_the_session_its_gate_and_footage_wrapper() {
    let gate: CommandGate = Arc::new(|_: &mut Session, id: &str, _: &Value| match id {
        "comp.info" => panic!("a gate with a bug"),
        _ => Err("not for agents".into()),
    });
    let wrap = FootageWrap { source: Arc::new(|footage| footage), recovery: Arc::new(|services| services) };
    let mut s = Session { command_gate: Some(gate), agent_footage: Some(wrap), ..Default::default() };
    let script = ["comp.new", "comp.info", "comp.new"].map(|id| json!({"command": id}).to_string()).join("\n");
    let report = replay::run(&mut s, &script, &replay::Options { keep_going: true, ..Default::default() });
    assert!(report.panicked, "{report:?}");
    assert_eq!(s.project.comps().count(), 0, "a refused command ran after the panic");
    let checked = catch_unwind(AssertUnwindSafe(|| s.check_gate("comp.info", &json!({}))));
    assert!(checked.is_err() && s.command_gate.is_some(), "check_gate lost the gate");
    let ran = catch_unwind(AssertUnwindSafe(|| s.without_gate(|_| panic!("a job with a bug"))));
    assert!(ran.is_err() && s.command_gate.is_some(), "without_gate lost the gate");
    assert!(s.agent_footage.is_some(), "without_gate lost the footage wrapper");
}

/// What runs without the gate may set the one for the commands that follow; the old one doesn't
/// come back over it.
#[test]
fn a_gate_set_while_the_session_has_none_stays() {
    let refuse: CommandGate = Arc::new(|_: &mut Session, _: &str, _: &Value| Err("no more commands".into()));
    let next = refuse.clone();
    let gate: CommandGate = Arc::new(move |s: &mut Session, _: &str, _: &Value| {
        s.command_gate = Some(next.clone());
        Err("the last one".into())
    });
    let stays = |run: &dyn Fn(&mut Session)| {
        let mut s = Session { command_gate: Some(gate.clone()), ..Default::default() };
        run(&mut s);
        s.command_gate.is_some_and(|g| Arc::ptr_eq(&g, &refuse))
    };
    assert!(stays(&|s| assert!(s.execute("comp.new", json!({})).is_err())), "execute");
    assert!(stays(&|s| assert!(s.check_gate("comp.new", &json!({})).is_err())), "check_gate");
    assert!(stays(&|s| s.without_gate(|s| s.command_gate = Some(refuse.clone()))), "without_gate");
    let set_and_panic = |s: &mut Session| {
        s.command_gate = Some(refuse.clone());
        panic!("a job with a bug")
    };
    assert!(stays(&|s| assert!(catch_unwind(AssertUnwindSafe(|| s.without_gate(set_and_panic))).is_err())), "after a panic");
}
