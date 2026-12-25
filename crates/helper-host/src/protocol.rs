//! The helper protocol, version [`PROTOCOL_VERSION`] (`docs/external-helpers.md`).
//!
//! Control messages are JSON, one per line. EffectCraft writes requests ([`Request`]) to the
//! helper's stdin; the helper writes replies ([`Reply`]) to its stdout, each line starting with
//! [`MAGIC`] so that anything else a helper (or a library it loads) prints is ignored. Pixels
//! never travel over the pipe: they live in the **frame exchange file** named in
//! [`Request::Hello`] and are addressed by [`ImageRef`]s (byte offset + size).

use std::collections::BTreeMap;

use effectcraft_effects::plugin::{ParamChange, PluginManifest};
use serde::{Deserialize, Serialize};

/// The protocol version this build speaks. A helper that answers `hello` with another version
/// is not used.
pub const PROTOCOL_VERSION: u32 = 1;

/// Every reply line from a helper starts with this (anything before it on the line, and lines
/// without it, are the helper's own output and only logged).
pub const MAGIC: &str = "@ec-helper ";

/// The argument EffectCraft starts helpers with.
pub const HELPER_ARG: &str = "--effectcraft-helper";

/// The longest control line either side accepts (bytes). Hidden parameters can carry a few MB.
pub const MAX_LINE: u64 = 256 << 20;

/// The most pixels one image may have (16384 × 16384).
pub const MAX_PIXELS: u64 = 1 << 28;

/// Bytes per pixel in the exchange file: premultiplied RGBA `f32`, native byte order.
pub const PIXEL_BYTES: u64 = 16;

/// An image in the frame exchange file: `width * height` premultiplied RGBA `f32` pixels, row 0
/// on top, starting `offset` bytes into the file. `origin` and `scale` are as in
/// [`effectcraft_effects::plugin::PluginImage`].
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct ImageRef {
    pub offset: u64,
    pub width: u32,
    pub height: u32,
    #[serde(default)]
    pub origin: [f64; 2],
    #[serde(default = "one")]
    pub scale: f64,
}

fn one() -> f64 {
    1.0
}

impl ImageRef {
    /// Pixels in the image, `None` when it is larger than [`MAX_PIXELS`].
    pub fn pixels(&self) -> Option<usize> {
        let n = u64::from(self.width).checked_mul(u64::from(self.height))?;
        (n <= MAX_PIXELS).then_some(n).and_then(|n| usize::try_from(n).ok())
    }
    /// Bytes the image takes in the exchange file.
    pub fn bytes(&self) -> Option<u64> {
        u64::try_from(self.pixels()?).ok()?.checked_mul(PIXEL_BYTES)
    }
}

/// One render of one effect instance.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RenderRequest {
    /// The effect id (as described by the helper).
    pub effect: String,
    /// A stable id of the applied effect instance ([`effectcraft_effects::plugin::PluginHost::instance_key`]).
    pub instance: u64,
    /// Layer time, seconds.
    pub time: f64,
    /// The buffer to process in place (already padded); the result is written back to it.
    pub frame: ImageRef,
    /// The layer's size in layer pixels.
    pub layer_size: [f64; 2],
    /// Flattened parameter values (plug-in API 2 rules).
    pub flat: Vec<f64>,
    /// Text / hidden parameter strings.
    #[serde(default)]
    pub texts: Vec<String>,
    /// Stored keyframe times in layer seconds by declared parameter id. Static parameters are omitted.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub key_times: BTreeMap<String, Vec<f64>>,
    pub frame_rate: f64,
    /// The layer's source range in layer-time seconds, when it has one.
    #[serde(default)]
    pub frame_range: Option<(f64, f64)>,
    /// No parameter changes over time: `flat` / `texts` are the values at every time, so the
    /// helper need not ask ([`Reply::ParamsAt`]). Sent only when true; `false` when absent.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub params_static: bool,
    /// The project's bits per channel (8, 16, 32); absent from an older EffectCraft (unknown).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bit_depth: Option<u32>,
}

/// EffectCraft → helper.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    /// First message: the protocol version and the frame exchange file to open (read + write).
    /// `buttons`: EffectCraft knows [`PluginParamKind::Button`](effectcraft_effects::plugin::PluginParamKind::Button); an older one, which can't read
    /// it, sends no `buttons` and gets the effects without their buttons.
    Hello {
        version: u32,
        frames: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        buttons: bool,
    },
    /// List the effects the helper offers → [`Reply::Effects`].
    Describe,
    /// Load more effects from a file or folder the user picked → [`Reply::Effects`] (only the
    /// new ones).
    Load { path: String },
    /// Transparent pixels to add around the buffer before [`Request::Render`] → [`Reply::Padding`].
    Padding { effect: String, instance: u64, time: f64, scale: f64, layer_size: [f64; 2], flat: Vec<f64>, texts: Vec<String> },
    /// Render → callbacks ([`Reply::InputAt`], ...) answered with [`Request::Image`] /
    /// [`Request::Params`], then [`Reply::Done`] or [`Reply::Error`].
    Render(RenderRequest),
    /// The answer to [`Reply::InputAt`] / [`Reply::LayerInput`]: the image, or `None`.
    Image { image: Option<ImageRef> },
    /// The answer to [`Reply::ParamsAt`]: flattened values and texts, or `None`. `same_texts`
    /// (only when the helper asked with `texts_known`): indexes of texts equal to the render
    /// request's, sent empty so a large text is not resent for every time asked.
    Params {
        values: Option<(Vec<f64>, Vec<String>)>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        same_texts: Vec<usize>,
    },
    /// The effect instance is gone; the helper may free what it keeps for it. No reply.
    Destroy { instance: u64 },
    /// Button `param` of the effect instance was pressed → [`Reply::Changes`] (what the
    /// plug-in set in response) or [`Reply::Error`]. Points in `flat` are in layer pixels.
    Press { effect: String, instance: u64, param: String, time: f64, layer_size: [f64; 2], flat: Vec<f64>, texts: Vec<String> },
    /// Parameters the effect instance set on its own since last asked → [`Reply::Changes`].
    Changes { effect: String, instance: u64 },
    /// Which of the helper's effects each preset file (of an extension the helper's hello
    /// listed in `presets`) holds presets for → [`Reply::PresetTargets`], one list per path.
    PresetTargets { paths: Vec<String> },
    /// The effects preset `path` holds, with its values (`pick`: which preset of a file holding
    /// several; points in layer pixels of `layer_size`) → [`Reply::Preset`] or [`Reply::Error`].
    ReadPreset {
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pick: Option<String>,
        layer_size: [f64; 2],
    },
    /// Heartbeat → [`Reply::Pong`].
    Ping,
    /// Exit. No reply. (Closing stdin means the same.)
    Shutdown,
}

/// One effect a helper offers.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RemoteEffect {
    /// The plug-in API 2 manifest (id, name, category, parameters).
    pub manifest: PluginManifest,
    /// Whether to ask [`Request::Padding`] before every render (otherwise no padding).
    #[serde(default)]
    pub padding: bool,
}

/// One preset a file holds for one of the helper's effects.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PresetTarget {
    pub effect: String,
    /// What lists show.
    pub name: String,
    /// What [`Request::ReadPreset`] needs to pick this preset in a file holding several.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pick: Option<String>,
}

/// One effect of a preset, with parameter values by parameter id.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PresetEffect {
    pub effect: String,
    pub values: Vec<(String, effectcraft_keyframe::Value)>,
}

/// Helper → EffectCraft.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Reply {
    /// Answer to [`Request::Hello`]. `loads` lists the file extensions [`Request::Load`] accepts
    /// (`["ofx"]`), empty when the helper loads nothing on request.
    Hello {
        version: u32,
        name: String,
        #[serde(default)]
        helper_version: String,
        #[serde(default)]
        loads: Vec<String>,
        /// Extensions of preset files the helper reads ([`Request::PresetTargets`]).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        presets: Vec<String>,
    },
    Effects {
        effects: Vec<RemoteEffect>,
        #[serde(default)]
        errors: Vec<String>,
    },
    Padding {
        pixels: u32,
    },
    /// During a render: the effect's input at another layer time.
    InputAt {
        time: f64,
    },
    /// During a render: the layer chosen in a layer parameter, at a layer time.
    LayerInput {
        param: String,
        time: f64,
    },
    /// During a render: the parameter values at another layer time. `texts_known`: the helper
    /// fills texts listed in the answer's `same_texts` from the render request.
    ParamsAt {
        time: f64,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        texts_known: bool,
    },
    /// The render finished; the result is in the request's frame. `varies`: the effect's picture
    /// changes over time even on a still input, so the host must not reuse one frame for every
    /// time (sent only when true).
    Done {
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        varies: bool,
    },
    /// Answer to [`Request::Press`] / [`Request::Changes`].
    Changes {
        changes: Vec<ParamChange>,
    },
    PresetTargets {
        targets: Vec<Vec<PresetTarget>>,
    },
    /// Answer to [`Request::ReadPreset`]; `skipped`: values no parameter took.
    Preset {
        effects: Vec<PresetEffect>,
        #[serde(default)]
        skipped: Vec<String>,
        /// A whole EffectCraft preset (the `.ecpreset` JSON), in place of `effects`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        preset: Option<serde_json::Value>,
    },
    /// The request failed (the helper keeps running).
    Error {
        message: String,
    },
    Pong,
}

/// A reply as one protocol line (with [`MAGIC`] and the newline).
pub fn reply_line(r: &Reply) -> Result<String, String> {
    serde_json::to_string(r).map(|s| format!("{MAGIC}{s}\n")).map_err(|e| e.to_string())
}

/// A request as one protocol line (with the newline).
pub fn request_line(r: &Request) -> Result<String, String> {
    serde_json::to_string(r).map(|s| format!("{s}\n")).map_err(|e| e.to_string())
}

/// Parse a helper output line: `Some` for a protocol line (after [`MAGIC`]), `None` for other
/// output.
pub fn parse_reply(line: &str) -> Option<Result<Reply, String>> {
    let at = line.find(MAGIC)?;
    let json = line.get(at + MAGIC.len()..)?.trim_end();
    Some(serde_json::from_str(json).map_err(|e| format!("bad reply from helper: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replies_round_trip_and_other_output_is_ignored() {
        let r = Reply::InputAt { time: 1.5 };
        let line = reply_line(&r).unwrap();
        assert_eq!(parse_reply(&line).unwrap().unwrap(), r);
        // A plug-in that printed without a newline doesn't break the protocol line.
        assert_eq!(parse_reply(&format!("loading...{line}")).unwrap().unwrap(), r);
        assert!(parse_reply("plug-in chatter").is_none());
        assert!(parse_reply("@ec-helper {nope").unwrap().is_err());
    }

    #[test]
    fn done_says_varies_only_when_true() {
        // An older helper's plain `done` still reads, and a still effect sends exactly that.
        assert_eq!(serde_json::from_str::<Reply>(r#"{"op":"done"}"#).unwrap(), Reply::Done { varies: false });
        assert_eq!(serde_json::to_string(&Reply::Done { varies: false }).unwrap(), r#"{"op":"done"}"#);
        let line = reply_line(&Reply::Done { varies: true }).unwrap();
        assert_eq!(parse_reply(&line).unwrap().unwrap(), Reply::Done { varies: true });
    }

    #[test]
    fn params_at_texts_known_and_same_texts_are_optional_on_the_wire() {
        // Old helpers / hosts: the plain forms still read and are still what's sent.
        assert_eq!(serde_json::from_str::<Reply>(r#"{"op":"params_at","time":2.0}"#).unwrap(), Reply::ParamsAt { time: 2.0, texts_known: false });
        assert_eq!(serde_json::to_string(&Reply::ParamsAt { time: 2.0, texts_known: false }).unwrap(), r#"{"op":"params_at","time":2.0}"#);
        let old = r#"{"op":"params","values":[[1.0],["a"]]}"#;
        let plain = Request::Params { values: Some((vec![1.0], vec!["a".into()])), same_texts: vec![] };
        assert_eq!(serde_json::from_str::<Request>(old).unwrap(), plain);
        assert_eq!(serde_json::to_string(&plain).unwrap(), old);
    }

    #[test]
    fn image_sizes_are_checked() {
        let r = ImageRef { offset: 0, width: 4, height: 2, origin: [0.0; 2], scale: 1.0 };
        assert_eq!(r.bytes(), Some(128));
        assert_eq!(ImageRef { width: u32::MAX, height: u32::MAX, ..r }.pixels(), None);
    }
}
