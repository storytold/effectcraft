//! The effect plug-in API, version [`PLUGIN_API_VERSION`].
//!
//! A plug-in is anything implementing [`EffectPlugin`]: a [`PluginManifest`] (stable id,
//! display name, Effects & Presets category, typed parameters) and a `render` that processes a
//! [`PluginFrame`] in place. [`register_plugin`] turns it into an ordinary [`EffectSpec`]:
//! instances are property groups like every built-in effect, so plug-in parameters animate,
//! take expressions, show in Effect Controls and are addressable by agents, and the effect is
//! applied by id (`effect.apply {"effect": "org.example.posterize"}`) like a built-in.
//!
//! Plug-ins come from Rust code (implement the trait and register it at start-up) or from
//! sandboxed WebAssembly modules (`effectcraft-plugin`, see `docs/plugins.md`), which implement
//! the same contract through a small C-like ABI.
//!
//! The contract (stable within an API version):
//! * pixels are premultiplied RGBA `f32` (0–1, may exceed 1 in 32 bpc projects), row-major,
//!   row 0 on top, in the layer's buffer, which may be scaled (preview resolution) and padded;
//! * parameters are flattened to `f64`s in declaration order: slider / angle / checkbox (0 or 1)
//!   / popup (0-based index) take one value, point two (**frame pixels**, already mapped to the
//!   buffer), colour four (RGBA 0–1); API 2 adds point3 (x, y mapped like a point, z as is),
//!   layer (one value: the layer id, -1 for none), and text / hidden strings, which take no
//!   slot and are read with [`PluginParams::text`];
//! * `time` is layer time in seconds; `scale` is the buffer's pixels per layer pixel (scale
//!   pixel distances like blur radii by it);
//! * rendering must be deterministic (same inputs, same output) and may run on several threads
//!   at once.
//!
//! API 2 (native plug-ins) adds [`EffectPlugin::padding`] and [`EffectPlugin::render_v2`], which
//! gets a [`PluginHost`] to read the effect's input or other layers at other times, and the extra
//! parameter kinds. External effect helpers (`effectcraft-helper-host`) are built on it.
//!
//! The WebAssembly ABI is versioned separately ([`WASM_API_VERSION`]): ABI 1 is `ec_render`;
//! ABI 2 adds `ec_render2`, which receives the layer's previous and next frames.

use std::sync::{Arc, OnceLock, RwLock};

use effectcraft_keyframe::Value;
use effectcraft_project::ParamUi;
use serde::{Deserialize, Serialize};

use crate::{Buf, EffectCtx, EffectSpec, ParamSpec, Params, RenderFn};

/// The plug-in API version this build implements (manifests with API 1 or 2 are accepted).
pub const PLUGIN_API_VERSION: u32 = 2;
/// The newest WebAssembly ABI this build implements (a module's `ec_api_version`). ABI 1 is
/// `ec_render`; ABI 2 adds `ec_render2` and the layer's neighbouring frames. This is separate
/// from the plug-in API version: a module's manifest `api` stays 1 or 2.
pub const WASM_API_VERSION: u32 = 2;
/// The oldest WebAssembly ABI this build still loads.
pub const MIN_WASM_API_VERSION: u32 = 1;

/// The most plug-in effects one process can register (commercial effect suites register a few hundred each).
pub const MAX_PLUGINS: usize = 1024;

/// The most transparent pixels a plug-in may ask [`EffectPlugin::padding`] to add per side.
const MAX_PADDING: u32 = 4096;

/// A plug-in parameter's kind, default and range.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum PluginParamKind {
    Slider {
        default: f64,
        #[serde(default)]
        min: f64,
        #[serde(default = "hundred")]
        max: f64,
        /// Slider range (defaults to min..max).
        #[serde(default, rename = "sliderMin")]
        slider_min: Option<f64>,
        #[serde(default, rename = "sliderMax")]
        slider_max: Option<f64>,
        #[serde(default = "two")]
        decimals: u8,
        /// Whole numbers (API 2; integer parameters): shown with 0 decimals.
        #[serde(default)]
        integer: bool,
    },
    Angle {
        #[serde(default)]
        default: f64,
    },
    Checkbox {
        #[serde(default)]
        default: bool,
    },
    Popup {
        options: Vec<String>,
        /// 0-based index.
        #[serde(default)]
        default: u32,
    },
    /// Default as fractions of the layer size (`[0.5, 0.5]` = centre).
    Point {
        #[serde(default = "centre")]
        default: [f64; 2],
    },
    /// RGBA, 0–1.
    Color {
        #[serde(default = "white")]
        default: [f64; 4],
    },
    /// API 2: a 3D point (x, y in frame pixels like [`PluginParamKind::Point`], z as is). The
    /// default is in layer pixels (not fractions).
    Point3 {
        #[serde(default)]
        default: [f64; 3],
    },
    /// API 2: another layer of the composition (flattens to its id, -1 for none).
    Layer,
    /// API 2: a string, shown as a text field; read with [`PluginParams::text`]. `browse`
    /// (`"file"` / `"folder"`) adds a button that fills it from the system's file or folder
    /// dialog, `filters` (`[{"name": "OpenEXR", "extensions": ["exr"]}]`) the file types offered;
    /// both are read leniently ([`PluginParamKind::browse`], [`PluginParamKind::file_filters`]):
    /// anything else means no button / no filter, never a refused manifest.
    Text {
        #[serde(default)]
        default: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        browse: Option<serde_json::Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        filters: Option<serde_json::Value>,
    },
    /// API 2: a string that is not shown (opaque plug-in data); read with [`PluginParams::text`].
    Hidden {
        #[serde(default)]
        default: String,
    },
    /// API 2, effect helpers only: a push button. It has no value: it takes no slot in the
    /// flattened values and none in the texts, is not animatable and is no property of the
    /// effect instance. Pressing it asks the plug-in ([`EffectPlugin::button`]), which may answer
    /// with parameter values to set.
    Button,
    /// API 2, effect helpers only: the name of an OpenEXR layer (channel group: `albedo`,
    /// `normals`, ...) of the footage shown by the layer chosen in Layer parameter `layer` of
    /// the same effect, read with [`PluginHost::layer_channel`]. Stored by name as a string (one
    /// entry of [`PluginParams::texts`], no slot in the flattened values); `default` is the
    /// name it starts with (empty: none).
    Channel {
        layer: String,
        #[serde(default)]
        default: String,
    },
}

/// What a text parameter's browse button picks ([`PluginParamKind::browse`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Browse {
    File,
    Folder,
}

/// One file type a file browse button offers ([`PluginParamKind::file_filters`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileFilter {
    /// What the dialog calls it (may be empty).
    pub name: String,
    /// Lower case, without the dot.
    pub extensions: Vec<String>,
}

/// The most file filters a browse button offers.
pub const MAX_FILTERS: usize = 16;
/// The most extensions one file filter has.
pub const MAX_FILTER_EXTENSIONS: usize = 32;

fn hundred() -> f64 {
    100.0
}
fn two() -> u8 {
    2
}
fn centre() -> [f64; 2] {
    [0.5, 0.5]
}
fn white() -> [f64; 4] {
    [1.0; 4]
}

impl PluginParamKind {
    /// How many `f64`s the parameter flattens to.
    pub fn width(&self) -> usize {
        match self {
            PluginParamKind::Point { .. } => 2,
            PluginParamKind::Point3 { .. } => 3,
            PluginParamKind::Color { .. } => 4,
            PluginParamKind::Text { .. } | PluginParamKind::Hidden { .. } | PluginParamKind::Channel { .. } | PluginParamKind::Button => 0,
            PluginParamKind::Slider { .. }
            | PluginParamKind::Angle { .. }
            | PluginParamKind::Checkbox { .. }
            | PluginParamKind::Popup { .. }
            | PluginParamKind::Layer => 1,
        }
    }
    /// Whether the parameter holds a string (it flattens to no `f64`s but one entry of
    /// [`PluginParams::texts`]).
    pub fn is_text(&self) -> bool {
        matches!(self, PluginParamKind::Text { .. } | PluginParamKind::Hidden { .. } | PluginParamKind::Channel { .. })
    }
    /// The manifest's name of the kind (`slider`, `button`, ...).
    pub fn type_name(&self) -> &'static str {
        match self {
            PluginParamKind::Slider { .. } => "slider",
            PluginParamKind::Angle { .. } => "angle",
            PluginParamKind::Checkbox { .. } => "checkbox",
            PluginParamKind::Popup { .. } => "popup",
            PluginParamKind::Point { .. } => "point",
            PluginParamKind::Color { .. } => "color",
            PluginParamKind::Point3 { .. } => "point3",
            PluginParamKind::Layer => "layer",
            PluginParamKind::Text { .. } => "text",
            PluginParamKind::Hidden { .. } => "hidden",
            PluginParamKind::Button => "button",
            PluginParamKind::Channel { .. } => "channel",
        }
    }
    /// What a text parameter's browse button picks (`browse`: `"file"` or `"folder"`, any case);
    /// `None` for anything else.
    pub fn browse(&self) -> Option<Browse> {
        let PluginParamKind::Text { browse: Some(b), .. } = self else { return None };
        match b.as_str()?.trim().to_ascii_lowercase().as_str() {
            "file" => Some(Browse::File),
            "folder" => Some(Browse::Folder),
            _ => None,
        }
    }
    /// A file browse button's file types (`filters`): at most [`MAX_FILTERS`] filters with a
    /// name and at most [`MAX_FILTER_EXTENSIONS`] extensions each (letters and digits, at most 16
    /// characters, a leading `.` or `*.` dropped). Entries that don't fit are left out; empty for
    /// anything but a text parameter with a file browse button.
    pub fn file_filters(&self) -> Vec<FileFilter> {
        let PluginParamKind::Text { filters: Some(f), .. } = self else { return vec![] };
        if self.browse() != Some(Browse::File) {
            return vec![];
        }
        let ext = |v: &serde_json::Value| -> Option<String> {
            let e = v.as_str()?.trim();
            let e = e.strip_prefix("*.").or_else(|| e.strip_prefix('.')).unwrap_or(e);
            (!e.is_empty() && e.len() <= 16 && e.chars().all(|c| c.is_ascii_alphanumeric())).then(|| e.to_ascii_lowercase())
        };
        f.as_array()
            .into_iter()
            .flatten()
            .filter_map(|f| {
                let extensions: Vec<String> = f.get("extensions")?.as_array()?.iter().filter_map(ext).take(MAX_FILTER_EXTENSIONS).collect();
                let name: String = f.get("name").and_then(serde_json::Value::as_str).unwrap_or("").trim().chars().take(64).collect();
                (!extensions.is_empty()).then_some(FileFilter { name, extensions })
            })
            .take(MAX_FILTERS)
            .collect()
    }
    /// Whether the parameter is a push button ([`PluginParamKind::Button`]): no value, no
    /// property.
    pub fn is_button(&self) -> bool {
        matches!(self, PluginParamKind::Button)
    }
    /// Whether the kind needs plug-in API 2 (WebAssembly plug-ins can't carry it).
    pub fn needs_v2(&self) -> bool {
        matches!(
            self,
            PluginParamKind::Point3 { .. }
                | PluginParamKind::Layer
                | PluginParamKind::Text { .. }
                | PluginParamKind::Hidden { .. }
                | PluginParamKind::Button
                | PluginParamKind::Channel { .. }
        )
    }
}

/// One parameter of a plug-in effect.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PluginParam {
    /// Stable id (the property's match name; letters, digits, `_`).
    pub id: String,
    pub name: String,
    /// API 2: the group / page path the parameter belongs to (`Advanced/Edges`). Hosts may
    /// ignore it.
    #[serde(default)]
    pub group: String,
    #[serde(flatten)]
    pub kind: PluginParamKind,
}

/// What a plug-in declares about itself.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PluginManifest {
    /// The plug-in API version it was written for (1, or 2 up to [`PLUGIN_API_VERSION`]).
    pub api: u32,
    /// Stable, reverse-domain effect id (`org.example.posterize`); `ec.` is reserved.
    pub id: String,
    pub name: String,
    /// Effects & Presets category: one of [`crate::CATEGORIES`] or a new one.
    pub category: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub params: Vec<PluginParam>,
}

impl PluginManifest {
    /// Check the manifest against this API version.
    pub fn validate(&self) -> Result<(), String> {
        // API 2 effects from large third-party suites can declare far more parameters.
        let max_params: usize = if self.api >= 2 { 4096 } else { 256 };
        // Opaque plug-in data can be large (some effects keep look-up tables of a few MB).
        const MAX_TEXT: usize = 64 << 20;
        if !(1..=PLUGIN_API_VERSION).contains(&self.api) {
            return Err(format!("plug-in `{}` targets plug-in API {} but this build implements API 1 to {PLUGIN_API_VERSION}", self.id, self.api));
        }
        let ok_id = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
        if !ok_id(&self.id) || self.id.starts_with("ec.") {
            return Err(format!("bad plug-in id `{}` (reverse-domain, letters, digits, `.`, `_`, `-`; `ec.` is reserved)", self.id));
        }
        if self.name.trim().is_empty() || self.category.trim().is_empty() {
            return Err(format!("plug-in `{}` needs a name and a category", self.id));
        }
        if self.params.len() > max_params {
            return Err(format!("plug-in `{}` has {} parameters (at most {max_params})", self.id, self.params.len()));
        }
        let mut seen = std::collections::HashSet::new();
        for p in &self.params {
            if p.id.is_empty() || !p.id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') || !seen.insert(p.id.as_str()) {
                return Err(format!("plug-in `{}`: bad or duplicate parameter id `{}`", self.id, p.id));
            }
            if let PluginParamKind::Popup { options, default } = &p.kind
                && (options.is_empty() || *default as usize >= options.len())
            {
                return Err(format!("plug-in `{}`: popup `{}` needs options and a default index in range", self.id, p.id));
            }
            if let PluginParamKind::Point3 { default } = &p.kind
                && default.iter().any(|v| !v.is_finite())
            {
                return Err(format!("plug-in `{}`: point3 `{}` needs a finite default", self.id, p.id));
            }
            if let PluginParamKind::Channel { layer, .. } = &p.kind
                && !self.params.iter().any(|q| q.id == *layer && matches!(q.kind, PluginParamKind::Layer))
            {
                return Err(format!("plug-in `{}`: channel `{}` needs `layer` to name a layer parameter of the effect", self.id, p.id));
            }
            if let PluginParamKind::Text { default, .. } | PluginParamKind::Hidden { default } | PluginParamKind::Channel { default, .. } = &p.kind
                && default.len() > MAX_TEXT
            {
                return Err(format!("plug-in `{}`: the default of `{}` is longer than {MAX_TEXT} bytes", self.id, p.id));
            }
            if let PluginParamKind::Slider { default, min, max, slider_min, slider_max, .. } = &p.kind {
                let (lo, hi) = (slider_min.unwrap_or(*min), slider_max.unwrap_or(*max));
                if [*default, *min, *max, lo, hi].iter().any(|v| !v.is_finite()) || min > max || lo > hi || default < min || default > max {
                    return Err(format!("plug-in `{}`: slider `{}` needs min ≤ default ≤ max (and sliderMin ≤ sliderMax)", self.id, p.id));
                }
            }
        }
        Ok(())
    }

    /// Total flattened parameter count.
    pub fn flat_len(&self) -> usize {
        self.params.iter().map(|p| p.kind.width()).sum()
    }
}

/// The pixels a plug-in renders, in place.
pub struct PluginFrame<'a> {
    pub width: u32,
    pub height: u32,
    /// Premultiplied RGBA, row-major (row 0 = top), `width * height` pixels.
    pub pixels: &'a mut [[f32; 4]],
    /// Buffer pixels per layer pixel (preview resolution).
    pub scale: f64,
    /// API 2: buffer-pixel position of layer pixel (0, 0) ([`Buf::offset`]; padding shifts it).
    pub origin: [f64; 2],
    /// API 2: the layer's bounds in layer pixels.
    pub layer_size: [f64; 2],
}

/// An image the host hands an API 2 plug-in (the input at another time, or another layer).
/// Same layout as [`PluginFrame`]: premultiplied RGBA, row 0 = top, `origin` = buffer pixels of
/// layer pixel (0, 0) in this image.
#[derive(Clone, Debug, Default)]
pub struct PluginImage {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<[f32; 4]>,
    pub origin: [f64; 2],
    pub scale: f64,
}

impl PluginImage {
    fn from_buf(b: Buf) -> PluginImage {
        PluginImage { width: b.img.width, height: b.img.height, pixels: b.img.data, origin: b.offset, scale: b.scale }
    }

    /// This image resampled onto a `width × height` buffer grid at `origin`/`scale` (the current
    /// frame's); the pixels unchanged when the grids already match.
    pub fn on_grid(&self, width: u32, height: u32, origin: [f64; 2], scale: f64) -> Vec<[f32; 4]> {
        if self.width == width && self.height == height && self.origin == origin && self.scale == scale {
            return self.pixels.clone();
        }
        let k = self.scale / scale.max(1e-9);
        let src = crate::Image { width: self.width, height: self.height, data: self.pixels.clone() };
        crate::util::gen_image(width, height, |x, y| {
            let lx = (x as f64 + 0.5 - origin[0]) * k + self.origin[0];
            let ly = (y as f64 + 0.5 - origin[1]) * k + self.origin[1];
            src.sample_bilinear(lx, ly)
        })
        .data
    }
}

/// Services available during an API 2 render ([`EffectPlugin::render_v2`]).
pub trait PluginHost {
    /// This effect's input (its layer with masks and the effects above this one) at another
    /// **layer time** in seconds, in its own extent (see [`PluginImage::origin`]; it is not
    /// padded). `None` when unavailable (adjustment layers, no host).
    fn input_at(&self, layer_time: f64) -> Option<PluginImage>;
    /// The layer chosen in Layer parameter `param_id` at **layer time** `layer_time` (converted
    /// to composition time), effects and masks applied, resampled into this layer's buffer
    /// (same size, origin and scale as the frame, centred when the layers differ in size).
    /// `None` when unset or unavailable.
    fn layer_input(&self, param_id: &str, layer_time: f64) -> Option<PluginImage>;
    /// All flattened parameter values (and texts) at another layer time.
    fn params_at(&self, layer_time: f64) -> Option<(Vec<f64>, Vec<String>)>;
    /// Stored keyframe times of a declared parameter, in ascending layer-time seconds.
    fn param_key_times(&self, _id: &str) -> Vec<f64> {
        Vec::new()
    }
    /// Composition frame rate (30 when unknown).
    fn frame_rate(&self) -> f64;
    /// Layer time of the current render, seconds.
    fn time(&self) -> f64;
    /// A stable id of the applied effect instance: the same on every frame of one effect on one
    /// layer, different for every layer and every application of the effect. Plug-ins that keep
    /// state between frames pool their native instances by it. 0 when unknown.
    fn instance_key(&self) -> u64 {
        0
    }
    /// The layer's source time range in **layer time** seconds as (first, end): the first source
    /// frame starts at `first` and the source ends at `end` (see [`crate::EffectEnv::layer_span`]).
    /// `None` when the source has no duration or the host does not know it (retimers then
    /// assume an unbounded range).
    fn frame_range(&self) -> Option<(f64, f64)> {
        None
    }
    /// The enabled masks of the effect's layer at the render time, in **buffer pixels** of the
    /// frame (vertices mapped like point parameters: layer pixels × scale + origin; tangents,
    /// feather and expansion × scale). Empty when the layer has none or the host doesn't know.
    fn masks(&self) -> Vec<crate::MaskPath> {
        vec![]
    }
    /// The masks of the layer chosen in Layer parameter `param_id` at **layer time**
    /// `layer_time`, in buffer pixels of the frame, placed as [`PluginHost::layer_input`] places
    /// that layer's pixels (centred when the layers differ in size); a text layer adds its glyph
    /// outlines. `None` when unset or unavailable.
    fn layer_masks(&self, _param_id: &str, _layer_time: f64) -> Option<Vec<crate::MaskPath>> {
        None
    }
    /// The channel group chosen in channel parameter `param_id` ([`PluginParamKind::Channel`])
    /// of the footage the layer in its Layer parameter shows (the effect's own layer when that has
    /// no layer chosen), at **layer time** `layer_time`:
    /// the source frame that layer's own picture shows then (its start, in point, time stretch,
    /// time remapping and footage interpretation applied; also outside its in and out points),
    /// none of its masks or effects, the group's channels mapped into RGBA by name as
    /// [`crate::AuxChannels::layer_image`] maps them, values as stored (linear, not premultiplied,
    /// not clamped), resampled into this frame's grid as [`PluginHost::layer_input`] places that
    /// layer (box filtered where the grid is coarser). `None` when no group is chosen, the layer
    /// is not footage or its footage has no such group.
    fn layer_channel(&self, _param_id: &str, _layer_time: f64) -> Option<PluginImage> {
        None
    }
}

/// Masks in effect space (layer pixels) moved by `shift` (layer pixels) and mapped onto a buffer
/// grid: points × `scale` + `offset`, tangents, feather and expansion × `scale`.
pub fn masks_to_buffer(masks: Vec<crate::MaskPath>, shift: [f64; 2], offset: [f64; 2], scale: f64) -> Vec<crate::MaskPath> {
    let pt = |v: [f64; 2]| [(v[0] + shift[0]) * scale + offset[0], (v[1] + shift[1]) * scale + offset[1]];
    let vec = |v: [f64; 2]| [v[0] * scale, v[1] * scale];
    masks
        .into_iter()
        .map(|mut m| {
            m.vertices = m.vertices.into_iter().map(pt).collect();
            m.in_tangents = m.in_tangents.into_iter().map(vec).collect();
            m.out_tangents = m.out_tangents.into_iter().map(vec).collect();
            m.feather = vec(m.feather);
            m.expansion *= scale;
            m
        })
        .collect()
}

/// The [`PluginHost::instance_key`] of the effect `ctx` renders: its instance seed (stable per
/// effect instance), offset so it is never 0.
pub fn ctx_instance_key(ctx: &EffectCtx) -> u64 {
    (1u64 << 32) | u64::from(ctx.seed)
}

/// The [`PluginHost::instance_key`] of the effect instance whose property group has uid `uid`
/// (renders seed an effect with its group's uid, so this is the key its renders have).
pub fn instance_key_for(uid: u64) -> u64 {
    (1u64 << 32) | (uid & u64::from(u32::MAX))
}

/// The user changed parameter `param` of an effect instance that asked to hear about it
/// ([`EffectPlugin::notify_params`]): never sent while rendering or evaluating expressions.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ParamChange {
    /// The parameter the user changed.
    pub param: String,
    /// The instance ([`PluginHost::instance_key`]).
    pub instance_key: u64,
    /// The layer time of the change, seconds.
    pub time: f64,
    /// The layer's size in layer pixels (the effect's layer bounds).
    pub layer_size: [f64; 2],
    /// Every parameter's value at `time` after the change, in property units, keyed by
    /// parameter id (see [`param_values`]); text and hidden parameters are in `texts`.
    pub values: serde_json::Map<String, serde_json::Value>,
    /// One string per text / hidden parameter, in declaration order.
    pub texts: Vec<String>,
    /// How long the host still waits for the answer, at most ([`param_change_timeout`] when
    /// `None`): what is left of the edit's wait. A plug-in that would take longer answers with an
    /// error (or is cut off) and the user's change is applied alone.
    pub budget: Option<std::time::Duration>,
}

/// The user pressed a button parameter ([`PluginParamKind::Button`]) of an effect instance
/// ([`EffectPlugin::button`]): never sent while rendering.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ButtonPress {
    /// The button's parameter id.
    pub param: String,
    /// The instance ([`PluginHost::instance_key`]).
    pub instance_key: u64,
    /// The current layer time, seconds.
    pub time: f64,
    /// The layer's size in layer pixels (the effect's layer bounds).
    pub layer_size: [f64; 2],
    /// The parameters' flattened values at `time`, as a render gets them, with points in layer
    /// pixels (no buffer: offset 0, scale 1).
    pub flat: Vec<f64>,
    /// The text / hidden parameters' strings at `time`, as a render gets them.
    pub texts: Vec<String>,
    /// Composition frame rate.
    pub frame_rate: f64,
}

/// What a plug-in answers a [`ButtonPress`].
#[derive(Clone, Debug, PartialEq)]
pub enum ButtonAnswer {
    /// Set these parameters (a JSON object of parameter id → value in the units of
    /// [`param_values`]; text and hidden parameters take a string). The host checks the whole
    /// answer ([`strict_values`]) and sets nothing when one entry doesn't fit. `message` is shown
    /// to the user. `sections` (a JSON object of group path → `true` expanded / `false` collapsed;
    /// `null` when absent) asks Effect Controls to twirl the effect's parameter sections open or
    /// closed; read leniently ([`section_states`]).
    SetParams { values: serde_json::Value, message: Option<String>, sections: serde_json::Value },
    /// Nothing to set.
    Done,
}

/// A parameter's `group` as Effect Controls reads it: the path's segments, trimmed, empty ones
/// dropped (`" A / /B "` → `["A", "B"]`).
pub fn group_path(group: &str) -> Vec<String> {
    group.split('/').map(str::trim).filter(|s| !s.is_empty()).map(str::to_string).collect()
}

/// The most section states one button answer sets ([`section_states`]).
pub const MAX_SECTION_STATES: usize = 256;

/// The section states of a button answer (`sections`: group path → `true` expanded / `false`
/// collapsed) that fit manifest `m`, each path normalised as [`group_path`] reads it and joined
/// with `/`: paths of at most 256 bytes naming a section of the manifest (a group path of a
/// parameter or a leading part of one), with a bool, at most [`MAX_SECTION_STATES`] of them.
/// Anything else is left out; anything but an object gives nothing.
pub fn section_states(m: &PluginManifest, raw: &serde_json::Value) -> Vec<(String, bool)> {
    let Some(obj) = raw.as_object() else { return vec![] };
    let groups: Vec<Vec<String>> = m.params.iter().map(|p| group_path(&p.group)).filter(|g| !g.is_empty()).collect();
    let mut out: Vec<(String, bool)> = vec![];
    for (path, v) in obj.iter().take(MAX_SECTION_STATES) {
        let (Some(open), true) = (v.as_bool(), path.len() <= 256) else { continue };
        let segs = group_path(path);
        if segs.is_empty() || !groups.iter().any(|g| g.starts_with(&segs)) {
            continue;
        }
        let key = segs.join("/");
        match out.iter_mut().find(|(k, _)| *k == key) {
            Some(e) => e.1 = open,
            None => out.push((key, open)),
        }
    }
    out
}

/// [`set_param_change_timeout`] (milliseconds; 0 = not set).
static CHANGE_TIMEOUT_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Set the edit wait ([`param_change_timeout`]); it wins over `EFFECTCRAFT_HELPER_EDIT_TIMEOUT`
/// (tests set it so the environment can't change them). Zero unsets it.
pub fn set_param_change_timeout(t: std::time::Duration) {
    CHANGE_TIMEOUT_MS.store(u64::try_from(t.as_millis()).unwrap_or(u64::MAX), std::sync::atomic::Ordering::Relaxed);
}

/// The longest one edit (or one command, such as a batch or a script, with all its edits) waits
/// for plug-ins to answer [`EffectPlugin::param_changed`], in all: [`set_param_change_timeout`],
/// else `EFFECTCRAFT_HELPER_EDIT_TIMEOUT` seconds (fractions allowed, at most 600), else 2 s.
/// Edits run on the thread that draws the interface, so it is short.
pub fn param_change_timeout() -> std::time::Duration {
    use std::time::Duration;
    match CHANGE_TIMEOUT_MS.load(std::sync::atomic::Ordering::Relaxed) {
        0 => {}
        ms => return Duration::from_millis(ms),
    }
    let env = std::env::var("EFFECTCRAFT_HELPER_EDIT_TIMEOUT").ok().and_then(|v| v.trim().parse::<f64>().ok()).filter(|s| s.is_finite() && *s > 0.0);
    env.map_or(Duration::from_secs(2), |s| Duration::from_secs_f64(s.min(600.0)))
}

/// The values of an effect instance's parameters for a [`ParamChange`], in property units keyed
/// by id: slider / angle numbers, checkbox `true`/`false`, popup 0-based index, point `[x, y]`
/// and point3 `[x, y, z]` in layer pixels, colour `[r, g, b, a]` 0–1, layer id or `null`. Text and
/// hidden parameters are left out (see [`flatten_texts`]). A parameter the instance doesn't have
/// reads as its manifest default, as in [`flatten_params`]; `layer_size` sizes a point default.
pub fn param_values(m: &PluginManifest, params: &Params, layer_size: [f64; 2]) -> serde_json::Map<String, serde_json::Value> {
    use serde_json::json;
    let mut out = serde_json::Map::new();
    for p in &m.params {
        let v = params.get(&p.id);
        let j = match &p.kind {
            PluginParamKind::Slider { default, .. } | PluginParamKind::Angle { default } => json!(v.map(Value::as_f64).unwrap_or(*default)),
            PluginParamKind::Checkbox { default } => json!(v.map(Value::as_bool).unwrap_or(*default)),
            PluginParamKind::Popup { default, .. } => json!(v.map(Value::as_enum).unwrap_or(*default)),
            PluginParamKind::Point { default } => json!(v.map(Value::as_vec2).unwrap_or([default[0] * layer_size[0], default[1] * layer_size[1]])),
            PluginParamKind::Point3 { default } => json!(v.map(Value::as_vec3).unwrap_or(*default)),
            PluginParamKind::Color { default } => json!(match v {
                Some(Value::Color(c)) => *c,
                Some(o) => o.as_color().map(f64::from),
                None => *default,
            }),
            PluginParamKind::Layer => json!(v.and_then(Value::as_layer)),
            PluginParamKind::Text { .. } | PluginParamKind::Hidden { .. } | PluginParamKind::Channel { .. } | PluginParamKind::Button => continue,
        };
        out.insert(p.id.clone(), j);
    }
    out
}

/// The longest string a text / hidden parameter may be set to by a [`ParamChange`] answer, and
/// the most string bytes one answer may set in all. Hidden parameters carry opaque plug-in data
/// (look-up tables of a few MB), so this is not smaller; it keeps one answer from growing the
/// project (and every undo step) by more.
pub const MAX_ANSWER_TEXT: usize = 16 << 20;

/// The entries of `raw` (a JSON object of parameter id → value, as a plug-in answers a
/// [`ParamChange`]) that are valid for manifest `m`, in the units of [`param_values`] (text and
/// hidden parameters take a string). Unknown ids, values of the wrong type or shape, numbers that
/// aren't finite, popup indices out of range or not whole and strings longer than
/// [`MAX_ANSWER_TEXT`] are left out, and strings once [`MAX_ANSWER_TEXT`] bytes of them are
/// taken; slider values are clamped to the slider's range. Anything but an object gives nothing.
pub fn checked_values(m: &PluginManifest, raw: &serde_json::Value) -> Vec<(String, serde_json::Value)> {
    let Some(obj) = raw.as_object() else { return vec![] };
    let mut out = vec![];
    let mut text_left = MAX_ANSWER_TEXT;
    for p in &m.params {
        let Some(j) = obj.get(&p.id) else { continue };
        if let Some(v) = checked_value(m, p, j, &mut text_left, false) {
            out.push((p.id.clone(), v));
        }
    }
    out
}

/// [`checked_values`] all or nothing, for the answer to a button ([`EffectPlugin::button`]):
/// every entry of `raw` must name a parameter of `m` that has a value (not a button) and carry a
/// value [`checked_values`] would keep, more strictly: a checkbox takes `true` / `false` or exactly
/// 0 / 1 and an integer slider a whole number (slider values are still clamped to the slider's
/// range, as `prop.set` clamps them); otherwise the whole answer is refused with the reason.
pub fn strict_values(m: &PluginManifest, raw: &serde_json::Value) -> Result<Vec<(String, serde_json::Value)>, String> {
    let obj = raw.as_object().ok_or("the values are not an object of parameter ids")?;
    let mut out = vec![];
    let mut text_left = MAX_ANSWER_TEXT;
    for (id, j) in obj {
        let p = m.params.iter().find(|p| &p.id == id).ok_or_else(|| format!("the effect has no parameter `{id}`"))?;
        if p.kind.is_button() {
            return Err(format!("`{id}` is a button: it has no value"));
        }
        let v = checked_value(m, p, j, &mut text_left, true).ok_or_else(|| format!("the value of `{id}` does not fit a {} parameter", p.kind.type_name()))?;
        out.push((id.clone(), v));
    }
    Ok(out)
}

/// One value of a plug-in's answer checked against its parameter `p` (see [`checked_values`]):
/// `None` when it doesn't fit. `text_left` is what the answer may still set of strings. `strict`
/// ([`strict_values`]): checkboxes take only a bool or exactly 0 / 1, integer sliders only whole
/// numbers.
fn checked_value(m: &PluginManifest, p: &PluginParam, j: &serde_json::Value, text_left: &mut usize, strict: bool) -> Option<serde_json::Value> {
    use serde_json::{Value as J, json};
    let num = |j: &J| j.as_f64().filter(|v| v.is_finite());
    let nums = |j: &J, n: &[usize]| -> Option<Vec<f64>> {
        let a = j.as_array().filter(|a| n.contains(&a.len()))?;
        a.iter().map(num).collect()
    };
    match &p.kind {
        PluginParamKind::Slider { min, max, integer, .. } => num(j).filter(|v| !(strict && *integer && v.fract() != 0.0)).map(|v| json!(v.clamp(*min, *max))),
        PluginParamKind::Angle { .. } => num(j).map(|v| json!(v)),
        PluginParamKind::Checkbox { .. } => j.as_bool().or_else(|| num(j).filter(|v| !strict || *v == 0.0 || *v == 1.0).map(|v| v != 0.0)).map(|b| json!(b)),
        PluginParamKind::Popup { options, .. } => num(j).filter(|v| v.fract() == 0.0 && *v >= 0.0 && *v < options.len() as f64).map(|v| json!(v as u64)),
        PluginParamKind::Point { .. } => nums(j, &[2]).map(|v| json!(v)),
        PluginParamKind::Point3 { .. } => nums(j, &[3]).map(|v| json!(v)),
        PluginParamKind::Color { .. } => nums(j, &[3, 4]).map(|mut v| {
            if v.len() == 3 {
                v.push(1.0);
            }
            json!(v)
        }),
        PluginParamKind::Layer => match j {
            J::Null => Some(J::Null),
            _ => match num(j) {
                Some(-1.0) => Some(J::Null),
                Some(v) if v >= 0.0 && v.fract() == 0.0 && v < 9.0e15 => Some(json!(v as u64)),
                _ => None,
            },
        },
        PluginParamKind::Text { .. } | PluginParamKind::Hidden { .. } | PluginParamKind::Channel { .. } => match j.as_str() {
            Some(s) if s.len() <= *text_left => {
                *text_left -= s.len();
                Some(json!(s))
            }
            Some(s) => {
                log::warn!("plug-in `{}`: `{}` ({} bytes) is left out: an answer sets at most {MAX_ANSWER_TEXT} bytes of text", m.id, p.id, s.len());
                None
            }
            None => None,
        },
        PluginParamKind::Button => None,
    }
}

/// Whether any registered plug-in declared [`EffectPlugin::notify_params`] (when none did, edits
/// skip looking for changes to report).
static ANY_NOTIFY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether some registered plug-in effect wants to hear about parameter changes
/// ([`EffectPlugin::notify_params`]).
pub fn any_notify_params() -> bool {
    ANY_NOTIFY.load(std::sync::atomic::Ordering::Relaxed)
}

/// The ids of the registered plug-in effects that declared [`EffectPlugin::notify_params`].
fn notifying() -> &'static RwLock<std::collections::HashSet<String>> {
    static N: OnceLock<RwLock<std::collections::HashSet<String>>> = OnceLock::new();
    N.get_or_init(Default::default)
}

/// Whether effect `id` is a registered plug-in that declared [`EffectPlugin::notify_params`]
/// (a set lookup: edits ask this for every effect they look at).
pub fn notifies(id: &str) -> bool {
    !id.starts_with("ec.") && notifying().read().map(|n| n.contains(id)).unwrap_or(false)
}

/// Parameter values for one render, flattened (see the module docs) with typed accessors.
pub struct PluginParams<'a> {
    pub manifest: &'a PluginManifest,
    pub flat: &'a [f64],
    /// One string per text / hidden parameter, in declaration order.
    pub texts: &'a [String],
}

impl PluginParams<'_> {
    fn slot(&self, id: &str) -> Option<&[f64]> {
        let mut at = 0;
        for p in &self.manifest.params {
            let w = p.kind.width();
            if p.id == id {
                return self.flat.get(at..at + w);
            }
            at += w;
        }
        None
    }
    /// Slider / angle / popup index / checkbox (0 or 1).
    pub fn f(&self, id: &str) -> f64 {
        self.slot(id).and_then(|s| s.first().copied()).unwrap_or(0.0)
    }
    pub fn b(&self, id: &str) -> bool {
        self.f(id) != 0.0
    }
    /// Point in frame pixels.
    pub fn point(&self, id: &str) -> [f64; 2] {
        self.slot(id).and_then(|s| Some([*s.first()?, *s.get(1)?])).unwrap_or([0.0; 2])
    }
    /// 3D point: x, y in frame pixels, z as is.
    pub fn point3(&self, id: &str) -> [f64; 3] {
        self.slot(id).and_then(|s| Some([*s.first()?, *s.get(1)?, *s.get(2)?])).unwrap_or([0.0; 3])
    }
    pub fn color(&self, id: &str) -> [f64; 4] {
        self.slot(id).and_then(|s| Some([*s.first()?, *s.get(1)?, *s.get(2)?, *s.get(3)?])).unwrap_or([1.0; 4])
    }
    /// The layer chosen in a layer parameter.
    pub fn layer(&self, id: &str) -> Option<u64> {
        self.slot(id).and_then(|s| s.first().copied()).filter(|v| *v >= 0.0).map(|v| v as u64)
    }
    /// A text / hidden parameter's string (empty for other ids).
    pub fn text(&self, id: &str) -> &str {
        let mut at = 0;
        for p in &self.manifest.params {
            if p.kind.is_text() {
                if p.id == id {
                    return self.texts.get(at).map(String::as_str).unwrap_or("");
                }
                at += 1;
            }
        }
        ""
    }
}

/// An effect plug-in.
pub trait EffectPlugin: Send + Sync {
    fn manifest(&self) -> &PluginManifest;
    /// Process `frame` in place. `time` is layer time in seconds. An error leaves the frame as
    /// it was (the error is logged once).
    fn render(&self, frame: &mut PluginFrame, params: &PluginParams, time: f64) -> Result<(), String>;
    /// Where the plug-in came from (a file path, `built-in`…), for listings.
    fn source(&self) -> String {
        "built-in".into()
    }
    /// API 2: transparent pixels to add on every side of the buffer before rendering (glows,
    /// blurs, regions of definition larger than the input), in buffer pixels. `layer_size` is
    /// the layer's size in layer pixels (the frame's [`PluginFrame::layer_size`]; 0 when unknown)
    /// and `instance_key` the [`PluginHost::instance_key`] this render will have.
    fn padding(&self, _params: &PluginParams, _time: f64, _scale: f64, _layer_size: [f64; 2], _instance_key: u64) -> u32 {
        0
    }
    /// API 2: [`EffectPlugin::padding`] with host services ([`PluginHost::masks`] in the
    /// buffer before padding). The default calls `padding`.
    fn padding_v2(&self, params: &PluginParams, time: f64, scale: f64, layer_size: [f64; 2], instance_key: u64, _host: &dyn PluginHost) -> u32 {
        self.padding(params, time, scale, layer_size, instance_key)
    }
    /// API 2: [`EffectPlugin::render`] with host services. The default calls `render`. May be
    /// called from several threads at once.
    fn render_v2(&self, frame: &mut PluginFrame, params: &PluginParams, time: f64, _host: &dyn PluginHost) -> Result<(), String> {
        self.render(frame, params, time)
    }
    /// Whether a render that fails leaves `frame`'s pixels untouched. Default false: the host
    /// then keeps a copy of the frame to put back. A plug-in that only writes its result once it
    /// has all of it (an external helper) says true and saves that copy of every frame; if
    /// writing that result itself fails part way, it clears the frame instead.
    fn keeps_frame_on_error(&self) -> bool {
        false
    }
    /// Whether rendering reads the layer at other times (its neighbouring frames). Default
    /// false; the render cache keys a layer with such an effect on its layer time. WebAssembly
    /// ABI 2 plug-ins return true.
    fn reads_other_times(&self) -> bool {
        false
    }
    /// The parameters (ids) whose changes by the user the plug-in wants to hear about through
    /// [`EffectPlugin::param_changed`] (a preset menu that sets other parameters, a "link"
    /// checkbox). Default none. Read when the plug-in is registered and on every edit.
    fn notify_params(&self) -> &[String] {
        &[]
    }
    /// The user changed one of the [`EffectPlugin::notify_params`] (Effect Controls, the
    /// timeline, `prop.set`, scripts; never while rendering or evaluating expressions). Returns
    /// other parameter values to set with the change, in one undo step, as `(id, value)` pairs in
    /// the units of [`param_values`]; the host checks them ([`checked_values`]) and ignores what
    /// doesn't fit. The host waits for the answer, so it must be quick. Default: nothing.
    fn param_changed(&self, _change: &ParamChange) -> Result<Vec<(String, serde_json::Value)>, String> {
        Ok(vec![])
    }
    /// The user pressed button parameter `press.param` ([`PluginParamKind::Button`]; Effect
    /// Controls, or `effect.pluginButton` over automation). The host waits for the answer and
    /// applies it as one undo step at the current time. An error is shown to the user. Default:
    /// the plug-in does not answer buttons.
    fn button(&self, _press: &ButtonPress) -> Result<ButtonAnswer, String> {
        Err(format!("{} does not answer buttons", self.manifest().name))
    }
}

static SLOTS: [OnceLock<Arc<dyn EffectPlugin>>; MAX_PLUGINS] = [const { OnceLock::new() }; MAX_PLUGINS];

/// Registered plug-in effects, in registration order.
fn plugin_specs() -> &'static RwLock<Vec<&'static EffectSpec>> {
    static P: OnceLock<RwLock<Vec<&'static EffectSpec>>> = OnceLock::new();
    P.get_or_init(|| RwLock::new(vec![]))
}

/// The registered plug-in effects.
pub fn plugins() -> Vec<&'static EffectSpec> {
    plugin_specs().read().map(|v| v.clone()).unwrap_or_default()
}

pub(crate) fn find_spec(id: &str) -> Option<&'static EffectSpec> {
    plugin_specs().read().ok()?.iter().copied().find(|spec| spec.id == id)
}

/// How many plug-in effects are registered. It only grows, so a changed count tells that effects
/// were registered since it was last read (helpers and plug-ins load after a project opened).
pub fn plugin_count() -> usize {
    plugin_specs().read().map(|v| v.len()).unwrap_or(0)
}

/// The last render error of each plug-in effect (cleared by its next good render), so the UI can
/// show it on the effect.
fn render_errors() -> &'static RwLock<std::collections::HashMap<String, String>> {
    static E: OnceLock<RwLock<std::collections::HashMap<String, String>>> = OnceLock::new();
    E.get_or_init(Default::default)
}

/// Why the last render of plug-in effect `id` failed, if it did (the frame was left as it was).
pub fn plugin_error(id: &str) -> Option<String> {
    render_errors().read().ok()?.get(id).cloned()
}

fn set_plugin_error(id: &str, error: Option<String>) {
    let Ok(mut m) = render_errors().write() else { return };
    match error {
        Some(e) => {
            m.insert(id.to_string(), e);
        }
        None => {
            m.remove(id);
        }
    }
}

/// The plug-in behind a registered effect id.
pub fn plugin(id: &str) -> Option<Arc<dyn EffectPlugin>> {
    SLOTS.iter().filter_map(|s| s.get()).find(|p| p.manifest().id == id).cloned()
}

/// Whether the registered plug-in `id` reads the layer at other times (its neighbouring frames),
/// so the render cache must key its layer on the layer time.
pub fn reads_other_times(id: &str) -> bool {
    SLOTS.iter().filter_map(|s| s.get()).any(|p| p.manifest().id == id && p.reads_other_times())
}

fn leak(s: &str) -> &'static str {
    Box::leak(s.to_string().into_boxed_str())
}

/// The property of a plug-in parameter; `None` for a button, which has none.
fn param_spec(p: &PluginParam) -> Option<ParamSpec> {
    let (default, ui) = match &p.kind {
        PluginParamKind::Slider { default, min, max, slider_min, slider_max, decimals, integer } => (
            Value::Scalar(*default),
            ParamUi::Slider {
                min: *min,
                max: *max,
                slider_min: slider_min.unwrap_or(*min),
                slider_max: slider_max.unwrap_or(*max),
                decimals: if *integer { 0 } else { *decimals },
            },
        ),
        PluginParamKind::Angle { default } => (Value::Scalar(*default), ParamUi::Angle),
        PluginParamKind::Checkbox { default } => (Value::Bool(*default), ParamUi::Checkbox),
        PluginParamKind::Popup { options, default } => (Value::Enum(*default), ParamUi::Popup { options: options.clone() }),
        PluginParamKind::Point { default } => (Value::Vec2(*default), ParamUi::Point),
        PluginParamKind::Color { default } => (Value::Color(*default), ParamUi::Color),
        PluginParamKind::Point3 { default } => (Value::Vec3(*default), ParamUi::Point3),
        PluginParamKind::Layer => (Value::Layer(None), ParamUi::Layer),
        PluginParamKind::Text { default, .. } => (Value::Str(default.clone()), ParamUi::Text),
        PluginParamKind::Hidden { default } => (Value::Str(default.clone()), ParamUi::Hidden),
        // (a channel group's name; Effect Controls shows the footage's groups in a popup)
        PluginParamKind::Channel { default, .. } => (Value::Str(default.clone()), ParamUi::Text),
        PluginParamKind::Button => return None,
    };
    Some(ParamSpec { id: leak(&p.id), name: leak(&p.name), default, ui })
}

/// Register a plug-in effect: it appears in Effects & Presets under its category and is
/// applied by id like a built-in. Fails for a bad manifest, a taken id or when
/// [`MAX_PLUGINS`] are registered.
pub fn register_plugin(plugin: Arc<dyn EffectPlugin>) -> Result<&'static EffectSpec, String> {
    let m = plugin.manifest().clone();
    m.validate()?;
    let mut specs = plugin_specs().write().map_err(|_| "plug-in registry poisoned".to_string())?;
    if crate::registry().iter().any(|s| s.id == m.id) || specs.iter().any(|s| s.id == m.id) {
        return Err(format!("an effect with id `{}` is already registered", m.id));
    }
    let slot = SLOTS
        .iter()
        .position(|s| s.get().is_none())
        .ok_or_else(|| format!("too many plug-in effects: a session registers at most {MAX_PLUGINS}; remove some plug-ins and restart EffectCraft"))?;
    if !plugin.notify_params().is_empty() {
        if let Ok(mut n) = notifying().write() {
            n.insert(m.id.clone());
        }
        ANY_NOTIFY.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    SLOTS[slot].set(plugin).map_err(|_| "plug-in slot taken".to_string())?;
    // Channel parameters say which footage channels the effect reads, before frames render, so
    // only those are decoded.
    let channels: Vec<(String, String)> = m
        .params
        .iter()
        .filter_map(|p| match &p.kind {
            PluginParamKind::Channel { layer, .. } => Some((p.id.clone(), layer.clone())),
            _ => None,
        })
        .collect();
    crate::layer_channel::declare_channel_params(&m.id, channels);
    let spec: &'static EffectSpec = Box::leak(Box::new(EffectSpec {
        id: leak(&m.id),
        name: leak(&m.name),
        category: leak(&m.category),
        params: m.params.iter().filter_map(param_spec).collect(),
        render: TRAMPOLINES[slot],
        gpu: false,
        float: true,
    }));
    specs.push(spec);
    Ok(spec)
}

/// Each slot needs its own `fn` (effect render functions are plain function pointers).
fn trampoline<const I: usize>(ctx: &EffectCtx, buf: Buf) -> Buf {
    run_slot(I, ctx, buf)
}

/// Concatenate `A` runs of `B` render functions (`N` = `A * B`), for the table below.
const fn concat<const A: usize, const B: usize, const N: usize>(parts: [[RenderFn; B]; A]) -> [RenderFn; N] {
    let mut out = [trampoline::<0> as RenderFn; N];
    let mut i = 0;
    while i < N {
        out[i] = parts[i / B][i % B];
        i += 1;
    }
    out
}

/// 16 trampolines `base ..= base + 15`.
macro_rules! t16 {
    ($b:expr) => {
        [
            trampoline::<{ $b }> as RenderFn,
            trampoline::<{ $b + 1 }> as RenderFn,
            trampoline::<{ $b + 2 }> as RenderFn,
            trampoline::<{ $b + 3 }> as RenderFn,
            trampoline::<{ $b + 4 }> as RenderFn,
            trampoline::<{ $b + 5 }> as RenderFn,
            trampoline::<{ $b + 6 }> as RenderFn,
            trampoline::<{ $b + 7 }> as RenderFn,
            trampoline::<{ $b + 8 }> as RenderFn,
            trampoline::<{ $b + 9 }> as RenderFn,
            trampoline::<{ $b + 10 }> as RenderFn,
            trampoline::<{ $b + 11 }> as RenderFn,
            trampoline::<{ $b + 12 }> as RenderFn,
            trampoline::<{ $b + 13 }> as RenderFn,
            trampoline::<{ $b + 14 }> as RenderFn,
            trampoline::<{ $b + 15 }> as RenderFn,
        ]
    };
}

/// Four runs of `$inner` (each `$n` long, starting `$n` apart) from `$b`: `$total` trampolines.
macro_rules! x4 {
    ($inner:ident, $b:expr, $n:literal, $total:literal) => {
        concat::<4, $n, $total>([$inner!($b), $inner!($b + $n), $inner!($b + 2 * $n), $inner!($b + 3 * $n)])
    };
}
macro_rules! t64 {
    ($b:expr) => {
        x4!(t16, $b, 16, 64)
    };
}
macro_rules! t256 {
    ($b:expr) => {
        x4!(t64, $b, 64, 256)
    };
}
macro_rules! t1024 {
    ($b:expr) => {
        x4!(t256, $b, 256, 1024)
    };
}

const TRAMPOLINES: [RenderFn; MAX_PLUGINS] = t1024!(0);

/// Flatten an instance's evaluated parameters for the plug-in (points mapped to frame pixels).
pub fn flatten(m: &PluginManifest, ctx: &EffectCtx, buf: &Buf) -> Vec<f64> {
    flatten_params(m, ctx.params, buf.offset, buf.scale, ctx.layer_size)
}

/// [`flatten`] for any evaluated parameters, with points mapped by buffer `offset` and `scale`.
/// A parameter the instance doesn't have (saved before the plug-in gained it, and not upgraded
/// yet, or restored by Undo) reads as its default in the manifest, not as 0; `layer_size` sizes a
/// point default, which is a fraction of the layer.
pub fn flatten_params(m: &PluginManifest, params: &Params, offset: [f64; 2], scale: f64, layer_size: [f64; 2]) -> Vec<f64> {
    let to_px = |q: [f64; 2]| (q[0] * scale + offset[0], q[1] * scale + offset[1]);
    let mut out = Vec::with_capacity(m.flat_len());
    for p in &m.params {
        let v = params.get(&p.id);
        match &p.kind {
            PluginParamKind::Point { default } => {
                let q = v.map(Value::as_vec2).unwrap_or([default[0] * layer_size[0], default[1] * layer_size[1]]);
                let (x, y) = to_px(q);
                out.extend([x, y]);
            }
            PluginParamKind::Point3 { default } => {
                let q = v.map(Value::as_vec3).unwrap_or(*default);
                let (x, y) = to_px([q[0], q[1]]);
                out.extend([x, y, q[2]]);
            }
            PluginParamKind::Color { default } => match v {
                Some(v) => out.extend(v.as_color().iter().map(|x| *x as f64)),
                None => out.extend(default),
            },
            PluginParamKind::Checkbox { default } => out.push(if v.map(Value::as_bool).unwrap_or(*default) { 1.0 } else { 0.0 }),
            PluginParamKind::Popup { default, .. } => out.push(v.map(Value::as_enum).unwrap_or(*default) as f64),
            PluginParamKind::Layer => out.push(v.and_then(Value::as_layer).map(|l| l as f64).unwrap_or(-1.0)),
            // (a button has no value: it takes no slot)
            PluginParamKind::Text { .. } | PluginParamKind::Hidden { .. } | PluginParamKind::Channel { .. } | PluginParamKind::Button => {}
            PluginParamKind::Slider { default, .. } | PluginParamKind::Angle { default } => out.push(v.map(Value::as_f64).unwrap_or(*default)),
        }
    }
    out
}

/// The strings of an instance's text / hidden parameters, in declaration order.
pub fn flatten_texts(m: &PluginManifest, params: &Params) -> Vec<String> {
    m.params
        .iter()
        .filter_map(|p| match &p.kind {
            PluginParamKind::Text { default, .. } | PluginParamKind::Hidden { default } | PluginParamKind::Channel { default, .. } => {
                Some(match params.get(&p.id) {
                    Some(Value::Str(s)) => s.clone(),
                    _ => default.clone(),
                })
            }
            _ => None,
        })
        .collect()
}

/// The host services of one render, on top of the effect context and the (padded) buffer.
struct RenderHost<'a, 'b> {
    ctx: &'a EffectCtx<'b>,
    manifest: &'a PluginManifest,
    width: u32,
    height: u32,
    offset: [f64; 2],
    scale: f64,
}

impl RenderHost<'_, '_> {
    /// The frame's pixel grid without pixels (what [`crate::util::fit_layer`] measures).
    fn grid(&self) -> Buf {
        Buf { img: crate::Image { width: self.width, height: self.height, data: vec![] }, offset: self.offset, scale: self.scale }
    }
}

impl PluginHost for RenderHost<'_, '_> {
    fn input_at(&self, layer_time: f64) -> Option<PluginImage> {
        let host = self.ctx.env.host?;
        host.self_at(layer_time, self.ctx.env.effect_index).map(PluginImage::from_buf)
    }

    fn layer_input(&self, param_id: &str, layer_time: f64) -> Option<PluginImage> {
        let ctx = self.ctx;
        let lid = ctx.params.get(param_id)?.as_layer()?;
        let other = if (layer_time - ctx.time).abs() < 1e-9 {
            ctx.layer_param(param_id, true)?
        } else {
            let host = ctx.env.host?;
            // Source / Masks show no effects; the default (Effects & Masks) does.
            let with_effects = !matches!(ctx.params.get(&crate::layer_source_id(param_id)).map(Value::as_enum), Some(0 | 1));
            host.layer_at(lid, ctx.env.comp_time + (layer_time - ctx.time), with_effects)?
        };
        let img = crate::util::fit_layer(ctx, &self.grid(), &other, false);
        Some(PluginImage { width: img.width, height: img.height, pixels: img.data, origin: self.offset, scale: self.scale })
    }

    fn params_at(&self, layer_time: f64) -> Option<(Vec<f64>, Vec<String>)> {
        let p = self.ctx.env.host?.params_at(layer_time)?;
        Some((flatten_params(self.manifest, &p, self.offset, self.scale, self.ctx.layer_size), flatten_texts(self.manifest, &p)))
    }

    fn param_key_times(&self, id: &str) -> Vec<f64> {
        self.ctx.env.host.map_or_else(Vec::new, |host| host.param_key_times(id))
    }

    fn frame_rate(&self) -> f64 {
        self.ctx.fps()
    }

    fn time(&self) -> f64 {
        self.ctx.time
    }

    fn instance_key(&self) -> u64 {
        ctx_instance_key(self.ctx)
    }

    fn frame_range(&self) -> Option<(f64, f64)> {
        self.ctx.env.layer_span
    }

    fn masks(&self) -> Vec<crate::MaskPath> {
        let Some(host) = self.ctx.env.host else { return vec![] };
        masks_to_buffer(host.mask_paths(), [0.0; 2], self.offset, self.scale)
    }

    fn layer_channel(&self, param_id: &str, layer_time: f64) -> Option<PluginImage> {
        let p = self.manifest.params.iter().find(|p| p.id == param_id)?;
        let PluginParamKind::Channel { layer, .. } = &p.kind else { return None };
        let group = match self.ctx.params.get(param_id)? {
            Value::Str(s) => s.trim(),
            _ => return None,
        };
        if group.is_empty() {
            return None;
        }
        let img = crate::layer_channel::layer_channel_image(self.ctx, &self.grid(), layer, group, layer_time)?;
        Some(PluginImage { width: img.width, height: img.height, pixels: img.data, origin: self.offset, scale: self.scale })
    }

    fn layer_masks(&self, param_id: &str, layer_time: f64) -> Option<Vec<crate::MaskPath>> {
        let ctx = self.ctx;
        let lid = ctx.params.get(param_id)?.as_layer()?;
        let (masks, size) = ctx.env.host?.layer_mask_paths(lid, ctx.env.comp_time + (layer_time - ctx.time))?;
        // Where `layer_input` puts that layer: centred on this one (see `fit_layer`).
        let shift = [(ctx.layer_size[0] - size[0]) * 0.5, (ctx.layer_size[1] - size[1]) * 0.5];
        Some(masks_to_buffer(masks, shift, self.offset, self.scale))
    }
}

fn run_slot(slot: usize, ctx: &EffectCtx, buf: Buf) -> Buf {
    let Some(plugin) = SLOTS[slot].get() else { return buf };
    let m = plugin.manifest();
    let texts = flatten_texts(m, ctx.params);
    let flat = flatten(m, ctx, &buf);
    let key = ctx_instance_key(ctx);
    let pad = {
        let host = RenderHost { ctx, manifest: m, width: buf.img.width, height: buf.img.height, offset: buf.offset, scale: buf.scale };
        plugin.padding_v2(&PluginParams { manifest: m, flat: &flat, texts: &texts }, ctx.time, buf.scale, ctx.layer_size, key, &host).min(MAX_PADDING)
    };
    // What a failed render leaves: the frame as it came. Padding makes a new buffer anyway, so
    // the one that came is kept as it is; otherwise it is copied, unless the plug-in leaves the
    // frame alone when it fails.
    let padded = if pad > 0 { buf.padded(pad) } else { None };
    let (before, mut buf) = match padded {
        Some(p) => (Some(buf), p),
        None if plugin.keeps_frame_on_error() => (None, buf),
        None => (Some(buf.clone()), buf),
    };
    // Padding moves the layer origin, which points are measured from.
    let flat = if pad > 0 { flatten(m, ctx, &buf) } else { flat };
    let params = PluginParams { manifest: m, flat: &flat, texts: &texts };
    let (width, height, offset, scale) = (buf.img.width, buf.img.height, buf.offset, buf.scale);
    let host = RenderHost { ctx, manifest: m, width, height, offset, scale };
    let mut frame = PluginFrame { width, height, pixels: &mut buf.img.data, scale, origin: offset, layer_size: ctx.layer_size };
    if let Err(e) = plugin.render_v2(&mut frame, &params, ctx.time, &host) {
        log::warn!("plug-in `{}`: {e}", m.id);
        set_plugin_error(&m.id, Some(e));
        return before.unwrap_or(buf);
    }
    if plugin_error(&m.id).is_some() {
        set_plugin_error(&m.id, None);
    }
    buf
}

#[cfg(test)]
mod notify_tests {
    use super::*;
    use serde_json::json;

    fn m() -> PluginManifest {
        let p = |id: &str, kind| PluginParam { id: id.into(), name: id.into(), group: String::new(), kind };
        PluginManifest {
            api: 2,
            id: "org.test.values".into(),
            name: "Values".into(),
            category: "Test".into(),
            version: String::new(),
            author: String::new(),
            description: String::new(),
            params: vec![
                p("s", PluginParamKind::Slider { default: 1.0, min: 0.0, max: 10.0, slider_min: None, slider_max: None, decimals: 1, integer: false }),
                p("c", PluginParamKind::Checkbox { default: false }),
                p("m", PluginParamKind::Popup { options: vec!["a".into(), "b".into()], default: 1 }),
                p("pt", PluginParamKind::Point { default: [0.5, 0.5] }),
                p("col", PluginParamKind::Color { default: [1.0; 4] }),
                p("l", PluginParamKind::Layer),
                p("t", PluginParamKind::Text { default: "x".into(), browse: None, filters: None }),
            ],
        }
    }

    #[test]
    fn values_are_in_property_units_and_texts_left_out() {
        let mut params = Params::default();
        params.values.insert("pt".into(), Value::Vec2([12.0, 34.0]));
        params.values.insert("m".into(), Value::Enum(1));
        params.values.insert("col".into(), Value::Color([0.1, 0.2, 0.3, 0.4]));
        params.values.insert("l".into(), Value::Layer(Some(5)));
        let v = param_values(&m(), &params, [1.0; 2]);
        assert_eq!(v["s"], json!(1.0), "the default when unset");
        assert_eq!(v["pt"], json!([12.0, 34.0]));
        assert_eq!(v["m"], json!(1));
        assert_eq!(v["col"], json!([0.1, 0.2, 0.3, 0.4]));
        assert_eq!(v["l"], json!(5));
        assert!(!v.contains_key("t"));
    }

    #[test]
    fn only_values_that_fit_are_kept() {
        let raw = json!({
            "s": 99, "c": 1, "m": 2, "pt": [1, 2, 3], "col": [1, 0, 0], "l": -1, "t": "y", "zz": 1
        });
        let got = checked_values(&m(), &raw);
        assert_eq!(
            got,
            vec![
                ("s".to_string(), json!(10.0)),
                ("c".to_string(), json!(true)),
                ("col".to_string(), json!([1.0, 0.0, 0.0, 1.0])),
                ("l".to_string(), serde_json::Value::Null),
                ("t".to_string(), json!("y")),
            ]
        );
        assert!(checked_values(&m(), &json!({"m": 0.5, "pt": [1, "x"], "l": 1.5, "t": 3, "s": "1"})).is_empty());
        assert!(checked_values(&m(), &json!([1, 2])).is_empty());
        assert_eq!(checked_values(&m(), &json!({"m": 1, "pt": [1.5, 2]})), vec![("m".into(), json!(1)), ("pt".into(), json!([1.5, 2.0]))]);
    }

    #[test]
    fn an_answer_sets_at_most_16_mb_of_text() {
        let mut man = m();
        for id in ["h1", "h2", "h3"] {
            man.params.push(PluginParam { id: id.into(), name: id.into(), group: String::new(), kind: PluginParamKind::Hidden { default: String::new() } });
        }
        let big = |n: usize| "x".repeat(n);
        // 10 MB fits; another 10 MB would pass 16 MB in all and is left out; a short one still fits.
        let got = checked_values(&man, &json!({"h1": big(10 << 20), "h2": big(10 << 20), "h3": "small"}));
        let ids: Vec<&str> = got.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(ids, ["h1", "h3"]);
        // One string over the limit is left out.
        assert!(checked_values(&man, &json!({"h1": big(MAX_ANSWER_TEXT + 1)})).is_empty());
    }
}

#[cfg(test)]
mod button_tests {
    use super::*;
    use serde_json::json;

    struct Inert(PluginManifest);

    impl EffectPlugin for Inert {
        fn manifest(&self) -> &PluginManifest {
            &self.0
        }
        fn render(&self, _: &mut PluginFrame, _: &PluginParams, _: f64) -> Result<(), String> {
            Ok(())
        }
    }

    /// Sliders `a` and `b` with button `go` between them, text `t`, button `end`, checkbox `on`
    /// and whole-number slider `n`.
    fn m(id: &str) -> PluginManifest {
        serde_json::from_value(json!({"api": 2, "id": id, "name": "Buttons", "category": "Test", "params": [
            {"id": "a", "name": "A", "type": "slider", "default": 1},
            {"id": "go", "name": "Go", "type": "button"},
            {"id": "b", "name": "B", "type": "slider", "default": 2},
            {"id": "t", "name": "T", "type": "text", "default": "x"},
            {"id": "end", "name": "End", "type": "button"},
            {"id": "on", "name": "On", "type": "checkbox"},
            {"id": "n", "name": "N", "type": "slider", "default": 1, "integer": true}
        ]}))
        .unwrap()
    }

    #[test]
    fn a_button_takes_no_slot_and_is_no_property() {
        let man = m("org.test.button.slots");
        let mut params = Params::default();
        params.values.insert("a".into(), Value::Scalar(3.0));
        params.values.insert("b".into(), Value::Scalar(4.0));
        let flat = flatten_params(&man, &params, [0.0; 2], 1.0, [1.0; 2]);
        let texts = flatten_texts(&man, &params);
        // The sliders sit where they would without the buttons (saved projects store them so).
        let without: PluginManifest = PluginManifest { params: man.params.iter().filter(|p| !p.kind.is_button()).cloned().collect(), ..man.clone() };
        assert_eq!(flat, flatten_params(&without, &params, [0.0; 2], 1.0, [1.0; 2]));
        assert_eq!(texts, flatten_texts(&without, &params));
        let pp = PluginParams { manifest: &man, flat: &flat, texts: &texts };
        assert_eq!((pp.f("a"), pp.f("b"), pp.text("t")), (3.0, 4.0, "x"));
        assert!(!param_values(&man, &params, [1.0; 2]).contains_key("go"));
        let spec = register_plugin(Arc::new(Inert(man))).unwrap();
        assert!(spec.params.iter().all(|p| p.id != "go" && p.id != "end"));
        assert_eq!(spec.params.len(), 5);
    }

    #[test]
    fn a_channel_takes_a_text_entry_and_no_slot() {
        let man: PluginManifest = serde_json::from_value(json!({"api": 2, "id": "org.test.channel.slots", "name": "Channels", "category": "Test", "params": [
            {"id": "a", "name": "A", "type": "slider", "default": 1},
            {"id": "src", "name": "Passes", "type": "layer"},
            {"id": "albedo", "name": "Albedo", "type": "channel", "layer": "src", "default": "diffuse"},
            {"id": "b", "name": "B", "type": "slider", "default": 2},
            {"id": "t", "name": "T", "type": "text", "default": "x"}
        ]}))
        .unwrap();
        man.validate().unwrap();
        let mut params = Params::default();
        params.values.insert("a".into(), Value::Scalar(3.0));
        params.values.insert("b".into(), Value::Scalar(4.0));
        let flat = flatten_params(&man, &params, [0.0; 2], 1.0, [1.0; 2]);
        let texts = flatten_texts(&man, &params);
        assert_eq!(flat, vec![3.0, -1.0, 4.0], "the channel takes no slot");
        assert_eq!(texts, vec!["diffuse".to_string(), "x".to_string()], "it is a text, in declaration order");
        let pp = PluginParams { manifest: &man, flat: &flat, texts: &texts };
        assert_eq!((pp.f("b"), pp.text("albedo"), pp.text("t")), (4.0, "diffuse", "x"));
        // `layer` must name a layer parameter of the effect.
        let mut bad = man.clone();
        bad.params[2].kind = PluginParamKind::Channel { layer: "a".into(), default: String::new() };
        assert!(bad.validate().is_err());
    }

    /// Groups are only how Effect Controls draws the parameters: the same values, texts and
    /// property ids as without them.
    #[test]
    fn groups_change_no_positions_or_ids() {
        let grouped: PluginManifest = serde_json::from_value(json!({"api": 2, "id": "org.test.groups.on", "name": "G", "category": "Test", "params": [
            {"id": "a", "name": "A", "type": "slider", "default": 1, "group": "Bloom"},
            {"id": "go", "name": "Go", "type": "button", "group": "Bloom/Advanced"},
            {"id": "t", "name": "T", "type": "text", "default": "x", "group": "Bloom/Advanced"},
            {"id": "b", "name": "B", "type": "slider", "default": 2}
        ]}))
        .unwrap();
        let plain = PluginManifest {
            id: "org.test.groups.off".into(),
            params: grouped.params.iter().map(|p| PluginParam { group: String::new(), ..p.clone() }).collect(),
            ..grouped.clone()
        };
        let mut params = Params::default();
        params.values.insert("a".into(), Value::Scalar(3.0));
        params.values.insert("b".into(), Value::Scalar(4.0));
        assert_eq!(flatten_params(&grouped, &params, [0.0; 2], 1.0, [1.0; 2]), flatten_params(&plain, &params, [0.0; 2], 1.0, [1.0; 2]));
        assert_eq!(flatten_texts(&grouped, &params), flatten_texts(&plain, &params));
        let ids = |m: PluginManifest| register_plugin(Arc::new(Inert(m))).unwrap().params.iter().map(|p| p.id).collect::<Vec<_>>();
        assert_eq!(ids(grouped), ids(plain));
    }

    /// `browse` and `filters` are read leniently: what doesn't fit means no button or no filter,
    /// never a refused manifest (and unknown keys are ignored).
    #[test]
    fn browse_and_filters_are_read_leniently() {
        let m: PluginManifest = serde_json::from_value(json!({"api": 2, "id": "org.test.browse", "name": "B", "category": "Test", "params": [
            {"id": "f", "name": "F", "type": "text", "browse": "File", "someday": true,
             "filters": [{"name": "OpenEXR", "extensions": ["exr", ".CXR", "*.tif", "bad ext", 7]}, {"name": "none", "extensions": []}, "junk"]},
            {"id": "d", "name": "D", "type": "text", "browse": "folder", "filters": [{"extensions": ["exr"]}]},
            {"id": "x", "name": "X", "type": "text", "browse": 5, "filters": {"no": "array"}},
            {"id": "y", "name": "Y", "type": "text", "browse": "anything"}
        ]}))
        .unwrap();
        m.validate().unwrap();
        let k = |i: usize| &m.params[i].kind;
        assert_eq!(k(0).browse(), Some(Browse::File));
        assert_eq!(k(0).file_filters(), vec![FileFilter { name: "OpenEXR".into(), extensions: vec!["exr".into(), "cxr".into(), "tif".into()] }]);
        assert_eq!((k(1).browse(), k(1).file_filters()), (Some(Browse::Folder), vec![]), "a folder takes no filters");
        assert_eq!((k(2).browse(), k(2).file_filters()), (None, vec![]));
        assert_eq!(k(3).browse(), None);
        let many: Vec<serde_json::Value> =
            (0..40).map(|i| json!({"name": format!("n{i}"), "extensions": (0..50).map(|j| format!("e{j}")).collect::<Vec<_>>()})).collect();
        let big = PluginParamKind::Text { default: String::new(), browse: Some(json!("file")), filters: Some(json!(many)) };
        let f = big.file_filters();
        assert!(f.len() <= MAX_FILTERS && f.iter().all(|f| f.extensions.len() <= MAX_FILTER_EXTENSIONS), "bounded");
    }

    #[test]
    fn a_button_answer_is_all_or_nothing() {
        let man = m("org.test.button.strict");
        let ok = strict_values(&man, &json!({"a": 5, "t": "y", "on": 1, "n": 3.0})).unwrap();
        assert_eq!(ok, vec![("a".to_string(), json!(5.0)), ("n".to_string(), json!(3.0)), ("on".to_string(), json!(true)), ("t".to_string(), json!("y"))]);
        for bad in [
            json!({"a": 5, "zz": 1}),
            json!({"a": 5, "b": "lots"}),
            json!({"a": 5, "go": 1}),
            json!({"t": 3}),
            json!([1, 2]),
            json!({"on": 2}),
            json!({"n": 2.5}),
        ] {
            assert!(strict_values(&man, &bad).is_err(), "{bad}");
        }
        // The lenient check of parameter changes still keeps what fits.
        assert_eq!(checked_values(&man, &json!({"a": 5, "zz": 1, "go": 1})), vec![("a".to_string(), json!(5.0))]);
    }
}

#[cfg(test)]
mod mask_tests {
    use super::*;
    use crate::{EffectEnv, EffectHost, LayerPixels, MaskPath};
    use std::sync::Mutex;

    /// What the plug-in below saw: its masks, the other layer's, and its padding's.
    static SEEN: Mutex<Option<(Vec<MaskPath>, Option<Vec<MaskPath>>, Vec<MaskPath>)>> = Mutex::new(None);
    static PAD_SEEN: Mutex<Vec<MaskPath>> = Mutex::new(Vec::new());

    struct Peek(PluginManifest);

    impl EffectPlugin for Peek {
        fn manifest(&self) -> &PluginManifest {
            &self.0
        }
        fn render(&self, _: &mut PluginFrame, _: &PluginParams, _: f64) -> Result<(), String> {
            Ok(())
        }
        fn padding_v2(&self, _: &PluginParams, _: f64, _: f64, _: [f64; 2], _: u64, host: &dyn PluginHost) -> u32 {
            *PAD_SEEN.lock().unwrap() = host.masks();
            2
        }
        fn render_v2(&self, _: &mut PluginFrame, _: &PluginParams, _: f64, host: &dyn PluginHost) -> Result<(), String> {
            let pad = PAD_SEEN.lock().unwrap().clone();
            *SEEN.lock().unwrap() = Some((host.masks(), host.layer_masks("other", 1.5), pad));
            Ok(())
        }
    }

    fn path(x: f64, y: f64) -> MaskPath {
        MaskPath {
            name: "M".into(),
            closed: true,
            mode: "add".into(),
            opacity: 1.0,
            feather: [1.0, 2.0],
            expansion: 3.0,
            vertices: vec![[x, y]],
            in_tangents: vec![[1.0, -1.0]],
            out_tangents: vec![[0.0, 2.0]],
            ..Default::default()
        }
    }

    /// Masks in effect space; the other layer (id 9) is 40×20 against this layer's 100×50, asked
    /// for at comp time 11.5.
    struct Host;

    impl EffectHost for Host {
        fn layer(&self, _: u64, _: bool) -> Option<LayerPixels> {
            None
        }
        fn audio(&self, _: u64, _: f64, _: usize, _: u32) -> Option<Vec<f32>> {
            None
        }
        fn mask_paths(&self) -> Vec<MaskPath> {
            vec![path(10.0, 20.0)]
        }
        fn layer_mask_paths(&self, id: u64, comp_time: f64) -> Option<(Vec<MaskPath>, [f64; 2])> {
            (id == 9 && (comp_time - 11.5).abs() < 1e-9).then(|| (vec![path(4.0, 6.0)], [40.0, 20.0]))
        }
    }

    #[test]
    fn masks_are_mapped_like_point_parameters() {
        let p = |id: &str, kind| PluginParam { id: id.into(), name: id.into(), group: String::new(), kind };
        let m = PluginManifest {
            api: 2,
            id: "org.test.maskpeek".into(),
            name: "Mask Peek".into(),
            category: "Test".into(),
            version: String::new(),
            author: String::new(),
            description: String::new(),
            params: vec![p("other", PluginParamKind::Layer), p("pt", PluginParamKind::Point { default: [0.0; 2] })],
        };
        let spec = register_plugin(Arc::new(Peek(m))).unwrap();
        let mut params = crate::Params::default();
        params.values.insert("other".into(), Value::Layer(Some(9)));
        params.values.insert("pt".into(), Value::Vec2([10.0, 20.0]));
        let env = EffectEnv { host: Some(&Host), comp_time: 11.0, ..Default::default() };
        let ctx = EffectCtx { params: &params, time: 1.0, layer_size: [100.0, 50.0], seed: 3, adjustment: false, env };
        let buf = Buf { img: crate::Image::new(8, 8), offset: [5.0, 7.0], scale: 2.0 };
        // The point parameter at the mask's vertex lands where the vertex does.
        let man = plugin(spec.id).unwrap().manifest().clone();
        let flat = flatten_params(&man, &params, [7.0, 9.0], 2.0, ctx.layer_size);
        let _ = crate::apply(spec, &ctx, buf);
        let (own, other, pad) = SEEN.lock().unwrap().clone().unwrap();
        // Padding: the buffer before padding (offset 5, 7); render: after 2 px (offset 7, 9).
        assert_eq!(pad[0].vertices, vec![[25.0, 47.0]]);
        assert_eq!(own[0].vertices, vec![[27.0, 49.0]]);
        assert_eq!(own[0].vertices[0].to_vec(), flat[1..3].to_vec(), "like the point parameter");
        assert_eq!(own[0].in_tangents, vec![[2.0, -2.0]]);
        assert_eq!(own[0].out_tangents, vec![[0.0, 4.0]]);
        assert_eq!((own[0].feather, own[0].expansion), ([2.0, 4.0], 6.0));
        // The other layer, centred on this one as `layer_input` places it: (4, 6) + (30, 15).
        let other = other.unwrap();
        assert_eq!(other[0].vertices, vec![[(4.0 + 30.0) * 2.0 + 7.0, (6.0 + 15.0) * 2.0 + 9.0]]);
    }
}

#[cfg(test)]
mod fallback_tests {
    use super::*;
    use serde_json::json;

    /// Asks for `pad` pixels of padding and fails; unless it says it keeps the frame on failure,
    /// it scribbles over the frame first.
    struct Fails {
        m: PluginManifest,
        pad: u32,
        keeps: bool,
    }

    impl EffectPlugin for Fails {
        fn manifest(&self) -> &PluginManifest {
            &self.m
        }
        fn padding(&self, _: &PluginParams, _: f64, _: f64, _: [f64; 2], _: u64) -> u32 {
            self.pad
        }
        fn render(&self, frame: &mut PluginFrame, _: &PluginParams, _: f64) -> Result<(), String> {
            if !self.keeps {
                frame.pixels.fill([9.0; 4]);
            }
            Err("failed".into())
        }
        fn keeps_frame_on_error(&self) -> bool {
            self.keeps
        }
    }

    /// A failed render leaves the frame as it came (size, place and pixels), padded or not, with
    /// or without the host's backup copy.
    #[test]
    fn a_failed_render_returns_the_frame_as_it_came() {
        for (i, (pad, keeps)) in [(0, false), (3, false), (0, true), (3, true)].into_iter().enumerate() {
            let m: PluginManifest =
                serde_json::from_value(json!({"api": 2, "id": format!("org.test.fallback.{i}"), "name": "Fails", "category": "Test", "params": []})).unwrap();
            let spec = register_plugin(Arc::new(Fails { m, pad, keeps })).unwrap();
            let img = crate::Image::filled(4, 3, [0.25, 0.5, 0.75, 1.0]);
            let params = Params::default();
            let ctx = EffectCtx { params: &params, time: 0.0, layer_size: [8.0, 6.0], seed: 0, adjustment: false, env: Default::default() };
            let out = (spec.render)(&ctx, Buf { img: img.clone(), offset: [1.0, 2.0], scale: 0.5 });
            assert_eq!((out.img.width, out.img.height, out.offset), (4, 3, [1.0, 2.0]), "pad {pad}, keeps {keeps}");
            assert_eq!(out.img.data, img.data, "pad {pad}, keeps {keeps}");
        }
    }
}
