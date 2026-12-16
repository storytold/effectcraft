#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    #[error("unknown command `{0}`")]
    UnknownCommand(String),
    #[error("command `{0}` is not available right now: {1}")]
    Disabled(String, String),
    #[error("invalid parameters for `{cmd}`: {msg}")]
    BadParams { cmd: String, msg: String },
    #[error("no active composition")]
    NoComp,
    /// A `comp` reference (name or id) that names no composition.
    #[error("no composition {0}")]
    NoSuchComp(String),
    /// An `instance` identity that names no template instance of the project as it is now: its
    /// project was replaced, an undo or history jump removed it, or its layer was deleted.
    #[error("instance {0} no longer exists: its project was replaced, or an undo, a history jump or a delete removed it")]
    InstanceGone(String),
    #[error("{0}")]
    Project(#[from] effectcraft_project::ProjectError),
    #[error("{0}")]
    Other(String),
    #[error(transparent)]
    Command(#[from] craft_command::CommandError),
    /// Refused because parts would be lost in a conversion; nothing changed. `losses` names them,
    /// `advice` how to go on (`file.importAep` / `file.exportAep` without `allowLosses`).
    #[error("{losses} ({advice})")]
    Refused { losses: String, advice: &'static str },
}

#[cfg(not(target_arch = "wasm32"))]
impl From<craft_plugin_host::invoke::CallError> for EngineError {
    fn from(e: craft_plugin_host::invoke::CallError) -> Self {
        EngineError::Other(format!("plug-in: {e}"))
    }
}

pub type Result<T> = std::result::Result<T, EngineError>;
