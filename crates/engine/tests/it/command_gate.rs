//! The command gate the desktop app sets while it runs an agent's request: it checks each command
//! the agent gives before it runs, not the commands that command runs in turn.
use std::sync::{Arc, Mutex};

use effectcraft_engine::{CommandGate, Session};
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
    let wrap = effectcraft_engine::FootageWrap { source: Arc::new(move |_| wrapper.clone()), recovery: Arc::new(|services| services) };
    let mut s = Session { command_gate: Some(gate(&seen)), agent_footage: Some(wrap), ..Default::default() };
    let own = s.footage.clone();
    s.without_gate(|s| s.execute("file.newProject", json!({}))).unwrap();
    assert!(Arc::ptr_eq(&s.footage, &own), "the app's own open took the agent's footage wrapper");
    assert!(s.agent_footage.is_some() && s.command_gate.is_some(), "the agent's scope didn't come back");
}
