//! Agents in the open window: Let AI agents use this window (Settings › AI Agents) lets agents into this
//! window; with the suite's `AI-MCP` flag the ArtCraft Launcher's switch decides instead.
//!
//! The switch, the control server, its token and the connection file `effectcraft-cli mcp` finds
//! the window by are the framework's (`craft_automation::agents::AgentSwitch` and `AgentLink`).
//! EffectCraft supplies its agent settings (saved by the desktop app, `agents.settings`), runs the
//! requests that arrive through its own control methods ([`crate::control::handle`]), and keeps
//! them inside the agent folders: the folders set on the Agents page of Settings, or
//! `Documents/ArtCraft/Agents/EffectCraft` for an empty one ([`AgentScope`], made by the desktop
//! app from the same folder checks a headless agent session runs under).

use std::path::PathBuf;
use std::sync::Arc;

use craft_automation::agents::{AgentLink, AgentLinkStatus, AgentSettings, AgentSwitch, LinkProblem};
use craft_automation::control::ControlChannel;
use craft_control::agents::AgentFolders;
use craft_ui::runtime::windows::WindowHost;
use serde_json::{Value, json};

use crate::control::{AgentScope, ControlRequest};

/// The UI command the Agents page runs to change the agent settings.
pub const SETTINGS_COMMAND: &str = "agents.settings";

/// Saves the agent settings and EffectCraft's own consent where `effectcraft-cli mcp` reads them:
/// `Some` saves that consent, `None` keeps the consent saved there now (another window may have
/// changed it). `Ok` is the consent saved; `Err` says why it couldn't save.
pub type SaveFn = Box<dyn Fn(&AgentSettings, Option<bool>) -> Result<bool, String>>;
/// The scope agent requests run in for these folders; `Err` when they can't be used (the scope
/// for no folder grants no file access).
pub type ScopeFn = Box<dyn Fn(&AgentFolders) -> Result<AgentScope, String>>;

/// The agents link of the open window.
pub struct Agents {
    /// The link; `None` while the launch options (`--control`) manage the control channel.
    link: Option<AgentLink>,
    /// The status shown while the launch options manage the control channel.
    launch: AgentLinkStatus,
    switch: AgentSwitch,
    settings: AgentSettings,
    /// EffectCraft's own consent: without the `AI-MCP` flag, agents may use this window.
    consent: bool,
    save: SaveFn,
    scope_for: ScopeFn,
    channel: Option<ControlChannel>,
    /// What agent requests may do now; `None` until the link runs.
    scope: Option<Arc<AgentScope>>,
    default_folder: Option<PathBuf>,
}

impl Agents {
    /// The link for the window, keeping its token and connection file in `settings_dir`, naming
    /// `app` (the version string) in the connection file, following `switch` with the saved
    /// `settings`; `save` stores the settings when the Agents page changes them, `scope_for` makes
    /// what agent requests may do with the agent folders.
    pub fn new(settings_dir: Option<PathBuf>, app: String, switch: AgentSwitch, settings: AgentSettings, save: SaveFn, scope_for: ScopeFn) -> Self {
        Self {
            link: Some(AgentLink::new(settings_dir, app)),
            launch: AgentLinkStatus::default(),
            switch,
            settings,
            consent: false,
            save,
            scope_for,
            channel: None,
            scope: None,
            default_folder: craft_control::agents::default_folder("EffectCraft"),
        }
    }

    /// The window was started with `--control port`: that channel stays as it is for the whole run
    /// and the Agents page says the launch options manage it.
    pub fn launched_with_control(mut self, port: u16) -> Self {
        self.link = None;
        self.launch.port = Some(port);
        self.launch.launch_flags = true;
        self
    }

    /// `consent` is EffectCraft's own consent saved before (`connectAgents`): without the `AI-MCP`
    /// flag it lets agents into this window.
    pub fn with_consent(mut self, consent: bool) -> Self {
        self.consent = consent;
        self
    }

    /// `default` replaces the default agent folder (tests).
    pub fn with_default_folder(mut self, default: Option<PathBuf>) -> Self {
        self.default_folder = default;
        self
    }

    /// The saved agent settings.
    pub fn settings(&self) -> &AgentSettings {
        &self.settings
    }

    /// Where the link stands, for the Agents page and `ui.inspect`.
    pub fn status(&self) -> &AgentLinkStatus {
        self.link.as_ref().map_or(&self.launch, AgentLink::status)
    }

    /// The suite's `AI-MCP` flag: the launcher's switch decides, and the Agents page shows.
    pub fn mcp_flag(&self) -> bool {
        self.switch.mcp_flag()
    }

    /// EffectCraft's own consent (`connectAgents`), which decides without the `AI-MCP` flag.
    pub fn consent(&self) -> bool {
        self.consent
    }

    /// Whether agents may use EffectCraft now: with the `AI-MCP` flag the launcher's switch,
    /// without it EffectCraft's own consent (Let AI agents use this window).
    pub fn allowed(&self) -> bool {
        self.switch.allows(self.consent)
    }

    /// Saves `settings` and `consent` (`None`: the consent saved now stays) and applies them on
    /// the next [`Self::sync`].
    pub fn set(&mut self, settings: AgentSettings, consent: Option<bool>) -> Result<(), String> {
        self.consent = (self.save)(&settings, consent)?;
        self.settings = settings;
        Ok(())
    }

    /// Brings the link in line with the switch and the settings: the control server starts, moves
    /// or stops, and the agent folders are opened again when they changed.
    pub fn sync(&mut self, host: &WindowHost) {
        let allowed = self.allowed();
        let Some(link) = self.link.as_mut() else { return };
        let update = link.sync(allowed.then_some(&self.settings), host);
        if update.stopped {
            self.channel = None;
        }
        if let Some(requests) = update.requests {
            self.channel = Some(ControlChannel::new(requests));
        }
        if !update.changed {
            return;
        }
        if link.status().port.is_none() {
            self.scope = None;
            return;
        }
        let folders = self.settings.folders_with(self.default_folder.as_deref());
        let scope = (self.scope_for)(&folders).or_else(|e| {
            link.note(LinkProblem::App(format!("Agents can't open or save files: {e}")));
            (self.scope_for)(&AgentFolders::default())
        });
        // Without a scope nothing an agent sends may run: the link stops taking requests.
        self.scope = scope.ok().map(Arc::new);
        if self.scope.is_none() {
            self.channel = None;
        }
    }

    /// Whether a request with `scope` may still run: agents may use EffectCraft, and the folders
    /// it was given are still the agent folders. A request queued before the switch turned off,
    /// or before the folders changed, doesn't run.
    pub fn still_allows(&self, scope: &Arc<AgentScope>) -> bool {
        self.allowed() && self.scope.as_ref().is_some_and(|current| Arc::ptr_eq(current, scope))
    }

    /// The next agent request to run, with what it may do. Requests whose client stopped waiting
    /// are answered and skipped.
    pub fn next_request(&mut self) -> Option<ControlRequest> {
        let scope = self.scope.clone()?;
        let request = self.channel.as_mut()?.next_request()?;
        Some(ControlRequest::for_agent(request.method, request.params, request.reply, scope, request.deadline))
    }

    /// `agents.settings`: without params, the settings and where the link stands; with params,
    /// saves those settings (`controlPort`, `readRoot`, `writeRoot`, `whenAppClosed`,
    /// `allowAgentControl`, and EffectCraft's own consent `connectAgents`).
    pub fn command(&mut self, params: &Value) -> Result<Value, String> {
        let given = params.as_object().filter(|p| !p.is_empty());
        if let Some(given) = given {
            let mut next = serde_json::to_value(&self.settings).map_err(|e| e.to_string())?;
            // Only a given `connectAgents` changes the consent; otherwise the saved one stays, so
            // a stale value of this window can't undo a change saved since.
            let mut consent = None;
            for (key, value) in given {
                match key.as_str() {
                    "connectAgents" => {
                        consent = Some(value.as_bool().ok_or_else(|| format!("`{SETTINGS_COMMAND}`: `connectAgents` takes true or false"))?);
                    }
                    "controlPort" | "readRoot" | "writeRoot" | "whenAppClosed" | "allowAgentControl" => next[key] = value.clone(),
                    _ => {
                        return Err(format!(
                            "`{SETTINGS_COMMAND}`: unknown setting `{key}` (controlPort, readRoot, writeRoot, whenAppClosed, allowAgentControl, connectAgents)"
                        ));
                    }
                }
            }
            let next: AgentSettings = serde_json::from_value(next).map_err(|e| format!("`{SETTINGS_COMMAND}`: {e}"))?;
            self.set(next, consent)?;
        }
        Ok(json!({
            "settings": self.settings,
            "connectAgents": self.consent,
            "status": self.status(),
            "allowed": self.allowed(),
            "mcpFlag": self.mcp_flag(),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use craft_control::agents::{AgentSwitch, CONNECTION_FILE};

    fn scope_for_test(folders: &AgentFolders) -> Result<AgentScope, String> {
        scope(folders)
    }

    fn scope(_: &AgentFolders) -> Result<AgentScope, String> {
        let gate: effectcraft_engine::CommandGate = Arc::new(|_: &mut effectcraft_engine::Session, _: &str, _: &Value| Ok(()));
        Ok(AgentScope { gate, check_write: Box::new(|_| Ok(())), folders: json!({}), footage: Arc::new(|f| f) })
    }

    fn agents(dir: &std::path::Path, switch: AgentSwitch) -> Agents {
        let mut settings = AgentSettings::default();
        settings.control_port = 0;
        // Saving without a new consent keeps the saved one, off here.
        let save: SaveFn = Box::new(|_, consent| Ok(consent.unwrap_or(false)));
        Agents::new(Some(dir.to_path_buf()), "EffectCraft test".into(), switch, settings, save, Box::new(scope)).with_default_folder(Some(dir.join("Agents")))
    }

    #[test]
    fn the_window_serves_agents_only_while_the_launcher_switch_names_it() {
        let ctx = egui::Context::default();
        crate::framework::install_headless(&ctx);
        let host = WindowHost::of(&ctx);
        let dir = tempfile::tempdir().unwrap();
        let mut off = agents(dir.path(), AgentSwitch::fixed(true, false));
        off.sync(&host);
        assert!(off.status().port.is_none() && !dir.path().join(CONNECTION_FILE).exists(), "listening with the switch off");
        assert!(off.next_request().is_none());
        let mut on = agents(dir.path(), AgentSwitch::fixed(true, true));
        on.sync(&host);
        assert!(on.status().port.is_some(), "{:?}", on.status());
        assert!(dir.path().join(CONNECTION_FILE).exists(), "the CLI finds the window through the connection file");
        // A request queued with the current folders may run; one from other folders, or any
        // once the switch is off, may not.
        let scope = on.scope.clone().expect("the link opened the agent folders");
        assert!(on.still_allows(&scope));
        assert!(!on.still_allows(&Arc::new(scope_for_test(&AgentFolders::default()).unwrap())));
        assert!(!off.still_allows(&scope), "a request ran with the switch off");
        drop(on);
        assert!(!dir.path().join(CONNECTION_FILE).exists(), "a closed window leaves no connection file");
    }

    /// Without the suite's `AI-MCP` flag, the window serves agents while Let AI agents use this window (the
    /// app's own consent) is on; with the flag that consent alone doesn't let agents in.
    #[test]
    fn without_the_flag_the_apps_own_consent_lets_agents_into_the_window() {
        let ctx = egui::Context::default();
        crate::framework::install_headless(&ctx);
        let host = WindowHost::of(&ctx);
        let dir = tempfile::tempdir().unwrap();
        let mut off = agents(dir.path(), AgentSwitch::fixed(false, false));
        off.sync(&host);
        assert!(off.status().port.is_none() && !dir.path().join(CONNECTION_FILE).exists(), "listening without consent");
        let mut on = agents(dir.path(), AgentSwitch::fixed(false, false)).with_consent(true);
        on.sync(&host);
        assert!(on.status().port.is_some(), "{:?}", on.status());
        assert!(dir.path().join(CONNECTION_FILE).exists(), "plain mcp finds the window through the connection file");
        // Turning the consent off through the settings command stops the link.
        on.command(&json!({"connectAgents": false})).unwrap();
        on.sync(&host);
        assert!(on.status().port.is_none() && !dir.path().join(CONNECTION_FILE).exists(), "still listening after consent was turned off");
        let mut flagged = agents(dir.path(), AgentSwitch::fixed(true, false)).with_consent(true);
        flagged.sync(&host);
        assert!(flagged.status().port.is_none(), "with the flag the launcher's switch decides");
    }
}
