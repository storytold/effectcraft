use super::{EngineError, Event, ItemId, Result, Session, Value, commands, guard};

/// Commands that run in the active comp also when `comp` names another one.
pub(crate) const IN_ACTIVE_COMP: &[&str] = &[
    // They tell which comp is active, and its selection and current time.
    "editor.state",
    "project.summary",
    // They select in the active comp only, or change the keys selected there: `comp` with `keys`
    // names other keys, and alone it is refused.
    "keys.select",
    "keys.delete",
    "keys.velocity",
    "keys.interpolation",
    // The still of a comp that is not active is its poster frame.
    "file.createProxy",
];

impl Session {
    /// The comp a command has to run in: the one `comp` names, when that is not the active one.
    fn comp_to_visit(&self, spec: &commands::CommandSpec, params: &Value) -> Result<Option<ItemId>> {
        let named = params.get("comp").is_some_and(|c| c.is_number() || c.is_string());
        if !named || IN_ACTIVE_COMP.contains(&spec.id) {
            return Ok(None);
        }
        match commands::comp_id(self, params) {
            Ok(comp) => Ok(Some(comp).filter(|c| self.active_comp_id() != Some(*c))),
            // A command that takes `comp` says itself what is wrong with it. One that does not would
            // go on in the active comp.
            Err(e) => match commands::accepted_params(spec.params) {
                Some(keys) if keys.iter().any(|k| k == "comp") => Ok(None),
                _ => Err(e.in_command(spec.id)),
            },
        }
    }

    pub fn new() -> Session {
        Session::default()
    }

    /// Run a command by id. With a [`Session::command_gate`], the gate checks it first; the
    /// commands it runs in turn are part of it and aren't checked again.
    pub fn execute(&mut self, id: &str, params: Value) -> Result<Value> {
        if let Some(gate) = self.command_gate.take() {
            let r = gate(self, id, &params).map_err(EngineError::Other).and_then(|()| self.execute(id, params));
            self.command_gate = Some(gate);
            return r;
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
        // A command does the same in a comp whether that comp is active or `comp` names it.
        let visit = self.comp_to_visit(spec, &params)?;
        // Last-resort guard: a panicking command reports an error instead of crashing the app.
        let nesting = crate::replay::Nesting::enter(spec.journal);
        let caught = guard::caught();
        if let Some(comp) = visit {
            self.visit_comp(comp);
        }
        let r = guard::guarded(&format!("command `{id}`"), || {
            let r = (spec.run)(self, &params);
            // Helpers and plug-ins register their effects after a project opened (Scan for Effect
            // Helpers, Load Effect Plug-in): the instances the project already has get their
            // parameters.
            self.upgrade_new_plugin_effects();
            r
        })
        .map_err(|e| e.in_command(id));
        if visit.is_some() {
            self.end_visit();
        }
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
        let r = gate(self, id, params);
        self.command_gate = Some(gate);
        r
    }

    /// Runs `f` without the [`Session::command_gate`] and the agent's footage wrapper
    /// ([`Session::agent_footage`]): work the app does on its own (a Watch Folder's poll, the
    /// reload of a changed project), not for the agent whose request or input is being handled.
    pub fn without_gate<R>(&mut self, f: impl FnOnce(&mut Session) -> R) -> R {
        let gate = self.command_gate.take();
        let footage = self.agent_footage.take();
        let r = f(self);
        if self.command_gate.is_none() {
            self.command_gate = gate;
        }
        if self.agent_footage.is_none() {
            self.agent_footage = footage;
        }
        r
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
