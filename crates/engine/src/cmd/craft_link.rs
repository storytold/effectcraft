//! `link.back`, Back to FilmCraft. The link crate depends on the engine, so it hands the runner in
//! ([`Session::link_back`]) and this row calls it. The row is enabled while a runner is set and the
//! active comp is bound to a Craft Link.

use serde_json::Value;

use super::CommandSpec;
use crate::{EngineError, Result, Session, cmd};

/// Command id of Back to FilmCraft.
pub const BACK_COMMAND: &str = "link.back";

/// What `link.back` runs. The link crate sets it with [`Session::set_link_back`].
pub type BackRunner = std::sync::Arc<dyn Fn(&mut Session, &Value) -> Result<Value> + Send + Sync>;

/// True when the active comp is the `comp` of some Craft Link binding.
pub fn comp_is_linked(s: &Session) -> bool {
    s.active_comp_id().is_some_and(|active| s.project.craft_links.values().any(|binding| binding.comp == active))
}

fn enabled(s: &Session) -> std::result::Result<(), String> {
    if s.link_back.is_none() {
        return Err("Craft Link is not running".into());
    }
    if comp_is_linked(s) { Ok(()) } else { Err("the active composition is not bound to a Craft Link".into()) }
}

fn run(s: &mut Session, p: &Value) -> Result<Value> {
    let runner = s.link_back.clone().ok_or_else(|| EngineError::Other("Craft Link is not running".into()))?;
    runner(s, p)
}

impl Session {
    /// Set what `link.back` runs.
    pub fn set_link_back(&mut self, runner: BackRunner) {
        self.link_back = Some(runner);
    }
}

pub fn specs() -> Vec<CommandSpec> {
    // Not journaled: it writes a movie and talks to another app, so replaying it is wrong.
    vec![CommandSpec { journal: false, ..cmd!("link.back", "Back to FilmCraft", [], None, "{}", enabled, run) }]
}
