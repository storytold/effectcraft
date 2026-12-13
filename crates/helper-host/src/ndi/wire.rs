//! The NDI output messages of `docs/ndi-helper-protocol.md`, one JSON object per line. Pictures
//! never go through the pipe: each is written to the frame exchange file at the region
//! `ndi.open` names.

use serde::{Deserialize, Serialize};

pub use crate::protocol::{HELPER_ARG, MAGIC, PROTOCOL_VERSION};

pub const NDI_VERSION: u32 = 1;

/// Replies are short; a longer line is a helper that is not behaving.
pub const MAX_LINE: usize = 1 << 20;

/// `len` bytes at `offset` in the exchange file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Region {
    pub offset: u64,
    pub len: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op")]
pub enum NdiRequest {
    #[serde(rename = "hello")]
    Hello { version: u32, frames: String, ndi: u32 },
    /// `frame` holds one picture: `width × height` pixels of 8-bit, non-premultiplied RGBA, rows
    /// top to bottom, no padding.
    #[serde(rename = "ndi.open")]
    Open { name: String, width: u32, height: u32, rate: [u32; 2], frame: Region },
    /// The picture in the open stream's `frame` region is ready; `frame` is a counter for the reply.
    #[serde(rename = "ndi.frame")]
    Frame { frame: u64 },
    #[serde(rename = "ndi.close")]
    Close,
    #[serde(rename = "ping")]
    Ping,
    #[serde(rename = "shutdown")]
    Shutdown,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NdiHello {
    pub version: u32,
    pub app_min: String,
    /// The NDI runtime was found and started.
    pub runtime: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op")]
pub enum NdiReply {
    #[serde(rename = "hello")]
    Hello {
        version: u32,
        name: String,
        #[serde(default)]
        helper_version: String,
        #[serde(default)]
        loads: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ndi: Option<NdiHello>,
    },
    #[serde(rename = "ndi.opened")]
    Opened,
    #[serde(rename = "ndi.sent")]
    Sent { frame: u64 },
    #[serde(rename = "ndi.closed")]
    Closed,
    #[serde(rename = "pong")]
    Pong,
    /// Something went wrong; `message` says what, for the user.
    #[serde(rename = "error")]
    Error { message: String },
}

pub fn request_line(r: &NdiRequest) -> Result<String, String> {
    let line = serde_json::to_string(r).map(|s| format!("{s}\n")).map_err(|e| e.to_string())?;
    if line.len() > MAX_LINE {
        return Err(format!("a request of {} bytes does not fit a control line", line.len()));
    }
    Ok(line)
}

/// `None` for a line without [`MAGIC`]: the helper's own output, ignored.
pub fn parse_reply(line: &str) -> Option<Result<NdiReply, String>> {
    let at = line.find(MAGIC)?;
    if line.len() > MAX_LINE {
        return Some(Err(format!("a reply of {} bytes is too long", line.len())));
    }
    Some(serde_json::from_str(line[at + MAGIC.len()..].trim()).map_err(|e| format!("can't read the helper's reply: {e}")))
}
