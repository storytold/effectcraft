use super::{EngineError, Event, Result, Session, Value, commands, guard};
use crate::{CommandGate, FootageWrap};

/// A session while it runs something without its [`Session::command_gate`], and maybe without
/// its [`Session::agent_footage`]. Dropping this puts them back, also when a panic unwinds: whoever
/// catches it goes on with the session, which must not be unguarded then. A gate or wrapper set
/// in the meantime stays.
struct Ungated<'a> {
    session: &'a mut Session,
    gate: Option<CommandGate>,
    footage: Option<FootageWrap>,
}

impl Drop for Ungated<'_> {
    fn drop(&mut self) {
        if self.session.command_gate.is_none() {
            self.session.command_gate = self.gate.take();
        }
        if self.session.agent_footage.is_none() {
            self.session.agent_footage = self.footage.take();
        }
    }
}

impl Session {
    pub fn new() -> Session {
        Session::default()
    }

    /// Run a command by id. With a [`Session::command_gate`], the gate checks it first; the
    /// commands it runs in turn are part of it and aren't checked again.
    pub fn execute(&mut self, id: &str, params: Value) -> Result<Value> {
        if let Some(gate) = self.command_gate.take() {
            let ungated = Ungated { session: self, gate: Some(gate.clone()), footage: None };
            return gate(ungated.session, id, &params).map_err(EngineError::Other).and_then(|()| ungated.session.execute(id, params));
        }
        if self.script_ui.render_host.is_some() && !crate::scriptui::allowed_during_render(id) {
            return Err(EngineError::Other(crate::scriptui::RENDER_WAIT_MESSAGE.into()));
        }
        // `engine.batch` refuses these as steps; refusing them here while a batch is open also
        // stops a step that runs one internally (a tutorial's Show Me opening the demo project)
        // from replacing or rewinding the history the batch folds onto.
        if self.history.batch_depth > 0 && commands::refused_in_batch(id, &params) {
            return Err(commands::bad(id, format!("`{id}` can't run inside a batch")));
        }
        let spec = commands::find(id).ok_or_else(|| EngineError::UnknownCommand(id.to_string()))?;
        // A state id that is not the current one is refused as bad params even when the command
        // is disabled (an empty undo stack), so the caller learns the state moved on.
        if matches!(id, "edit.undo" | "edit.redo" | "edit.history") {
            commands::check_expect(self, &params, id)?;
        }
        commands::check_merge(id, &params)?;
        if let Err(why) = (spec.enabled)(self) {
            // Explicit targets (agents, scripts) don't need a UI selection.
            // An `instance` identity names its target; a stale one is refused by the command.
            let explicit = (matches!(id, "essential.set" | "essential.pushToComp" | "essential.revert") && params.get("instance").is_some_and(|i| !i.is_null()))
                || (["layer", "layers", "prop", "keys", "vertices"].iter().any(|k| params.get(k).is_some()) && commands::has_comp(self).is_ok())
                || ["item", "items"].iter().any(|k| params.get(k).is_some())
                // An explicit composition (the enablement looks at the active one).
                || params.get("comp").is_some_and(|c| !c.is_null() && self.resolve_comp(Some(c)).is_ok());
            if !explicit {
                return Err(EngineError::Disabled(id.to_string(), why));
            }
        }
        // Last-resort guard: a panicking command reports an error instead of crashing the app.
        let nesting = crate::replay::Nesting::enter(spec.journal);
        let caught = guard::caught();
        let r = guard::guarded(&format!("command `{id}`"), || {
            let r = (spec.run)(self, &params);
            // Helpers and plug-ins register their effects after a project opened (Scan for Effect
            // Helpers, Load Effect Plug-in): the instances the project already has get their
            // parameters.
            self.upgrade_new_plugin_effects();
            r
        })
        .map_err(|e| e.in_command(id));
        let r = crate::replay::after_command(self, id, &params, &nesting, caught, r)?;
        self.learn_observe(id, &params);
        if spec.journal && !nesting.inside_journaled() {
            // Revert and Open Recent resolve a file the parameters may not name. Store
            // the successful read as an explicit open boundary while its resolved path is known.
            let entry = if matches!(id, "file.revert" | "file.openRecent") {
                self.path.as_ref().map(|path| ("file.open".to_string(), serde_json::json!({"path": path})))
            } else {
                None
            };
            self.journal.push(entry.unwrap_or_else(|| (id.to_string(), params)));
            if self.journal.len() > 10_000 {
                self.journal.drain(..1000);
            }
        }
        Ok(r)
    }

    /// [`Session::execute`] for agents and scripts (MCP, CLI, control channel): unknown top-level
    /// parameters are rejected with the accepted keys instead of being silently ignored.
    pub fn execute_checked(&mut self, id: &str, params: Value) -> Result<Value> {
        let spec = commands::find(id).ok_or_else(|| EngineError::UnknownCommand(id.to_string()))?;
        commands::check_params(spec, &params)?;
        self.execute(id, params)
    }

    /// [`Session::execute`] for a command a script asked for (the JavaScript engine's
    /// `app.run`, ScriptUI callbacks…). The command and everything it runs count as the script's:
    /// it may not change the settings that limit scripts (Settings ▸ Scripting & Expressions ▸
    /// Application Scripting), which only the user can, from the UI, CLI or control channel.
    pub fn execute_for_script(&mut self, id: &str, params: Value) -> Result<Value> {
        self.script_calls.0 = self.script_calls.0.saturating_add(1);
        let r = self.execute(id, params);
        self.script_calls.0 = self.script_calls.0.saturating_sub(1);
        r
    }

    /// Runs the [`Session::command_gate`] on a command that doesn't go through
    /// [`Session::execute`] (the UI's own ids); `Ok` without a gate.
    pub fn check_gate(&mut self, id: &str, params: &Value) -> std::result::Result<(), String> {
        let Some(gate) = self.command_gate.take() else { return Ok(()) };
        let ungated = Ungated { session: self, gate: Some(gate.clone()), footage: None };
        gate(ungated.session, id, params)
    }

    /// Runs `f` without the [`Session::command_gate`] and the agent's footage wrapper
    /// ([`Session::agent_footage`]): work the app does on its own (a Watch Folder's poll, the
    /// reload of a changed project), not for the agent whose request or input is being handled.
    pub fn without_gate<R>(&mut self, f: impl FnOnce(&mut Session) -> R) -> R {
        let (gate, footage) = (self.command_gate.take(), self.agent_footage.take());
        let ungated = Ungated { session: self, gate, footage };
        f(ungated.session)
    }

    /// Whether the command running was issued by a script ([`Session::execute_for_script`]).
    pub fn running_for_script(&self) -> bool {
        self.script_calls.0 > 0
    }

    /// Whether `id` names a known command whose `enabled` predicate returns `Ok` for this session;
    /// an unknown id or a predicate error reads as disabled.
    pub fn is_enabled(&self, id: &str) -> bool {
        if self.script_ui.render_host.is_some() && !crate::scriptui::allowed_during_render(id) {
            return false;
        }
        commands::find(id).is_some_and(|c| (c.enabled)(self).is_ok())
    }

    pub fn toast(&mut self, msg: impl Into<String>) {
        self.events.push(Event::Toast { message: msg.into(), error: false });
    }

    pub fn drain_events(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.events)
    }
}
