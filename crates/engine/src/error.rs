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
    /// Refused because parts would be lost in a conversion; nothing changed. `losses` names them,
    /// `advice` how to go on (`file.importAep` / `file.exportAep` without `allowLosses`).
    #[error("{losses} ({advice})")]
    Refused { losses: String, advice: &'static str },
}

impl EngineError {
    /// Names `cmd` in invalid parameters that were raised without a command (the shared parameter
    /// readers do not know which command they serve).
    pub(crate) fn in_command(self, cmd: &str) -> Self {
        match self {
            EngineError::BadParams { cmd: c, msg } if c.is_empty() => EngineError::BadParams { cmd: cmd.into(), msg },
            e => e,
        }
    }
}

pub type Result<T> = std::result::Result<T, EngineError>;
