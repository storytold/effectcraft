//! The EffectCraft document model.
//!
//! `Project` → items (folders, compositions, footage, solids) → `Comp` → `Layer` → property tree
//! ([`props`]). Compositions, and each layer within them ([`Layers`]), sit behind `Arc` so undo
//! snapshots share everything that did not change.

#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

pub mod ae_order;
pub mod build;
pub mod dolby_vision;
pub mod essential;
mod file_check;
pub mod limits;
pub mod matchnames;
pub mod props;
pub mod render_queue;
pub mod render_templates;
pub mod sequence;
pub mod styles;
pub mod swatches;
pub mod tracking;

use std::collections::BTreeMap;
use std::sync::Arc;

pub use effectcraft_color::ColorSpace;
use effectcraft_color::{BlendMode, Label};
use effectcraft_time::{FrameRate, Tick};
pub use props::{Expression, FeatherFalloff, GroupKind, MaskMode, MaskMotionBlur, Node, ParamUi, PropGroup, Property, Uid, parse_path};
use serde::{Deserialize, Serialize};

pub use effectcraft_keyframe as keyframe;
pub use effectcraft_keyframe::{Keyframe, Value};

mod comp;
mod dirty;
mod footage;
mod item;
mod layer;
mod layers;
mod reach;
mod settings;

pub use comp::{Comp, CompIds, Guide, Renderer, Resolution, assign_comp_ids};
pub use footage::{
    AlphaMode, CineonSettings, CineonUnits, FieldOrder, Footage, FootageKind, PCRAFT_MAX_INPUT, Proxy, Solid, SourceLayer, VIDEO_EXTENSIONS, cineon_log_to_lin,
};
pub use item::NO_LAYER;
pub use item::{Heard, Item, ItemId, ItemKind, LayerId};
pub use layer::{
    AutoOrient, FrameBlend, Layer, LayerSource, LightKind, MatteKind, PrimitiveKind, Quality, Sampling, Switches, TrackMatte, is_audio_effect,
    reads_other_frames, text_layer_name,
};
pub use layers::Layers;
pub use reach::{ExprReach, PixelReach, expression_reach};
pub use settings::{
    APP_VERSION, BitDepth, ColorEngine, CuePoint, HdrMode, Marker, ProjectError, ProjectSettings, SCHEMA_EFFECT_SPACE, SCHEMA_VERSION, SavedView,
    TimeDisplayStyle, is_newer_version, saved_by, saved_view,
};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Project {
    pub schema: u32,
    pub settings: ProjectSettings,
    pub items: BTreeMap<ItemId, Item>,
    pub next_id: u64,
    /// The Render Queue (Composition ▸ Add to Render Queue).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub render_queue: Vec<render_queue::RenderQueueItem>,
    /// Render Settings / Output Module templates and their defaults.
    #[serde(default, skip_serializing_if = "render_templates::RenderTemplates::is_default")]
    pub render_templates: render_templates::RenderTemplates,
    /// Render Queue preferences (Notify, storage overflow folders).
    #[serde(default, skip_serializing_if = "render_queue::RenderQueuePrefs::is_default")]
    pub render_prefs: render_queue::RenderQueuePrefs,
    /// Project palettes and swatches, the theme each palette shows and linked solids ([`swatches`]).
    #[serde(default, skip_serializing_if = "swatches::Swatches::is_empty")]
    pub swatches: swatches::Swatches,
    /// The identities of the template instances in this state ([`essential::InstanceIds`]). Not
    /// saved: a project that is opened starts with new ones.
    #[serde(skip)]
    pub instance_ids: essential::InstanceIds,
    /// The identities of the compositions in this state ([`CompIds`]). Not saved: a project that
    /// is opened starts with new ones.
    #[serde(skip)]
    pub comp_ids: CompIds,
    /// Which value this is ([`ProjectIdentity`]). Not saved: every value has its own.
    #[serde(skip)]
    pub identity: ProjectIdentity,
}

/// The identity of one [`Project`] value, for caches that outlive a render: no two values made in
/// this process have the same number, whereas the address of a dropped project is given out again.
/// A new, loaded or cloned project takes a number of its own; a value changed in place keeps it. It
/// is no part of the content: it always compares equal, prints the same and is not saved.
pub struct ProjectIdentity(u64);

impl ProjectIdentity {
    pub fn number(&self) -> u64 {
        self.0
    }
}

impl Default for ProjectIdentity {
    fn default() -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        ProjectIdentity(NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
    }
}

impl Clone for ProjectIdentity {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl PartialEq for ProjectIdentity {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl std::fmt::Debug for ProjectIdentity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ProjectIdentity")
    }
}

#[cfg(test)]
mod tests;
