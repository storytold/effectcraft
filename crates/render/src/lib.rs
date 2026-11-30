//! The EffectCraft compositor (CPU reference path).
//!
//! `Renderer::comp_frame` renders a composition at a time:
//! bottom-to-top over visible layers → **source** (solid, footage, text, shapes, precomp) →
//! **masks** → **effects** → **transform** (2D affine or 3D projective through the active camera,
//! with motion blur sub-samples) → **track matte** → **blend** with the layer's mode and opacity.
//! Adjustment layers run their effects on everything below, limited by their own bounds/masks.

#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

pub mod audio;
pub mod auto;
pub mod cache;
pub mod color;
pub mod disk_cache;
use color::Region;
pub mod eval;
pub mod masks;
pub mod memory;
pub mod passes;
pub mod reads;
pub mod shapes;
pub mod styles;
pub mod text;
pub mod three_d;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

pub use auto::{AutoKey, AutoPick, AutoTicket};
pub use cache::{CacheStats, LayerCache, LayerStore, PrefetchStore};
use effectcraft_color::BlendMode;
use effectcraft_effects::{Buf, EffectCtx, EffectEnv, EffectHost, LayerPixels, Params};
use effectcraft_geom::{Mat3, Mat4, vec2};
use effectcraft_project::{Comp, Footage, FootageKind, FrameBlend, GroupKind, ItemId, ItemKind, Layer, LayerSource, MatteKind, Project, Quality, Sampling};
pub use effectcraft_raster::Image;
use effectcraft_raster::{WarpOpts, composite_warp_changed};
use effectcraft_time::{FrameRate, TICKS_PER_SECOND, Tick};
pub use eval::{EvalCtx, ExprHost, effect_bounds, source_size};
use rayon::prelude::*;

mod accel;
mod footage;
mod frames;
mod fx_host;
mod layers;
mod opts;
mod pipeline;

pub use accel::{Accelerator, Backend, FrameMemory, FxStep, FxTarget};
pub use footage::{
    CancellableFootage, FloatCurve, FootageSource, LocalizeConfig, LocalizeReport, NoFootage, is_vector_footage, missing_item_problem, vector_fit,
};
pub use frames::{
    adaptive_samples, blend_frames, cineon_frame, content_bounds, extended_region, field_frame, frame_position, frame_size, interpret_pixels, kurbo_path,
    mix_window, render_frame, roi_inside,
};
#[cfg(test)]
use fx_host::FxHost;
use fx_host::MAX_FX_DEPTH;
pub(crate) use fx_host::comp_scene;
pub use fx_host::essential_overrides;
pub use layers::{Placement, StyledLayer};
pub(crate) use opts::Collapse3d;
pub use opts::{LayerTiming, RenderOpts};
use opts::{MAX_THROUGH, Through};
pub use pipeline::{Collapsed, FootagePicture, MediaOverride, PropertyOverride};

/// The deepest nested comp whose precomp layers still collapse their transformations: a layer
/// with Collapse Transformations in a comp nested deeper than this is rendered flattened.
pub const MAX_COLLAPSE_DEPTH: usize = 12;

pub struct Renderer<'a> {
    pub project: &'a Project,
    pub footage: &'a dyn FootageSource,
    pub expr: Option<&'a dyn ExprHost>,
    pub opts: RenderOpts,
    /// Processed-layer cache shared across frames (see [`cache`]). `None` renders everything.
    pub cache: Option<&'a LayerCache>,
    /// Where the source files this render reads are noted (see [`reads`]): the frame's own,
    /// from the footage source and from the buffers the layer cache serves. `None` records
    /// nothing for the frame (buffers kept in the layer cache still record theirs).
    pub reads: Option<&'a reads::ReadLog>,
    /// Optional per-layer timing sink (`frame --bench` / perf readouts).
    pub profile: Option<&'a std::sync::Mutex<Vec<LayerTiming>>>,
    /// This render's own work counters, besides the process totals (#4301 S0,
    /// [`memory::work`]): set by tests and readouts that need one render's exact counts.
    pub work: Option<&'a memory::work::Work>,
    /// GPU backend used when [`RenderOpts::backend`] asks for it.
    pub accel: Option<&'a dyn Accelerator>,
    /// Current nesting depth (precomp recursion guard).
    depth: usize,
    /// The project's colour pipeline (bit depth, working space, linear blending).
    pub(crate) pipe: color::Pipe,
    /// Collapsed precomp being drawn into its parent: nested comp pixels → parent comp pixels
    /// (before the output scale).
    outer: Option<Mat3>,
    /// Opacity of the collapsed precomp layers this comp is drawn through.
    opacity_mul: f32,
    /// Collapsed precomp: nested 3D layers join the parent's 3D space.
    pub(crate) collapse3d: Option<Collapse3d<'a>>,
    /// Switches inherited from the precomp layers this comp is rendered through (see
    /// [`RenderOpts::nested_switches`]): the worst quality and whether motion blur is allowed.
    pub(crate) inherited: Option<(Quality, bool)>,
    /// Classic 3D depth of field is left to an accelerator ([`three_d::Plane3d::dof`]).
    pub(crate) defer_dof: bool,
    /// This renderer draws into the top-level frame's canvas (the top comp, or a collapsed
    /// precomp drawn straight into it): the region of interest's offset applies.
    top: bool,
    /// The collapsed precomp layers this comp is drawn through, outermost first: motion blur
    /// re-evaluates their transforms at each sub-sample (see [`Renderer::buf_matrix_at`]).
    through: [Option<Through<'a>>; MAX_THROUGH],
    /// More collapsed levels than [`MAX_THROUGH`]: their motion is not blurred.
    through_lost: bool,
    /// Layer-space consumers must not use the viewport raster optimization.
    pub(crate) whole_raster: bool,
    /// Nested comp frames made during this top-level frame (#4301 S2, [`PrecompMemo`]).
    pub(crate) precomps: Option<&'a PrecompMemo>,
}

/// Nested comp frames rendered during one top-level frame, by their frame key
/// (`cache::precomp_keys`), for the precomps more than one layer of the project uses (#4301
/// S2): a precomp drawn by two layers renders once per frame. Held for that frame only, and to
/// at most [`PRECOMP_MEMO_BYTES`].
#[derive(Default)]
pub struct PrecompMemo {
    frames: std::sync::Mutex<(std::collections::HashMap<u64, std::sync::Arc<Buf>>, usize)>,
    /// How many layers of the project use each comp as their source (made on first use).
    users: std::sync::OnceLock<std::collections::HashMap<ItemId, usize>>,
}

/// The most bytes of nested frames one frame's [`PrecompMemo`] holds.
pub const PRECOMP_MEMO_BYTES: usize = 256 << 20;

impl PrecompMemo {
    pub(crate) fn get(&self, key: u64) -> Option<std::sync::Arc<Buf>> {
        self.frames.lock().ok()?.0.get(&key).cloned()
    }

    pub(crate) fn put(&self, key: u64, buf: std::sync::Arc<Buf>) {
        let bytes = buf.img.data.len() * std::mem::size_of::<effectcraft_raster::Px>();
        if let Ok(mut g) = self.frames.lock()
            && g.1 + bytes <= PRECOMP_MEMO_BYTES
        {
            g.1 += bytes;
            g.0.insert(key, buf);
        }
    }

    /// Whether more than one layer of `project` draws comp `item`.
    pub(crate) fn shared(&self, project: &Project, item: ItemId) -> bool {
        let users = self.users.get_or_init(|| {
            let mut n = std::collections::HashMap::new();
            for it in project.items.values() {
                if let ItemKind::Comp(c) = &it.kind {
                    for l in c.layers.iter() {
                        if let LayerSource::Comp { item } = l.source {
                            *n.entry(item).or_insert(0) += 1;
                        }
                    }
                }
            }
            n
        });
        users.get(&item).copied().unwrap_or(0) > 1
    }
}

#[cfg(test)]
mod tests;
