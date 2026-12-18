//! Process-wide breakdown of successful image transfers. Readback format counters
//! partition image traffic. Synchronous readback reasons and the final effect of
//! a materialized chain are subsets of that traffic, never additional bytes.

use std::collections::BTreeMap;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

#[derive(Default)]
pub(crate) struct Count {
    count: AtomicU64,
    bytes: AtomicU64,
}

impl Count {
    const fn new() -> Self {
        Self { count: AtomicU64::new(0), bytes: AtomicU64::new(0) }
    }

    pub(crate) fn add(&self, len: usize) {
        self.bytes.fetch_add(len as u64, Relaxed);
        self.count.fetch_add(1, Relaxed);
    }

    fn snapshot(&self) -> ReadbackCount {
        ReadbackCount { count: self.count.load(Relaxed), bytes: self.bytes.load(Relaxed) }
    }
}

/// Cumulative image payload for a transfer category, excluding row padding.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct TransferCount {
    pub count: u64,
    pub bytes: u64,
}

pub type ReadbackCount = TransferCount;

pub(crate) static PICTURE: Count = Count::new();
pub(crate) static CANVAS_UPLOAD: Count = Count::new();
pub(crate) static OTHER_UPLOAD: Count = Count::new();
pub(crate) static LAYER: Count = Count::new();
static SHAPE: Count = Count::new();
static TEXT: Count = Count::new();
static FOOTAGE: Count = Count::new();
static COMP: Count = Count::new();
static SOLID: Count = Count::new();

pub(crate) fn layer(source: &effectcraft_project::LayerSource) -> &'static Count {
    use effectcraft_project::LayerSource;
    match source {
        LayerSource::Shape => &SHAPE,
        LayerSource::Text => &TEXT,
        LayerSource::Footage { .. } => &FOOTAGE,
        LayerSource::Comp { .. } => &COMP,
        LayerSource::Solid { .. } => &SOLID,
        _ => &LAYER,
    }
}

/// Partition of actual RGBA image uploads. Cache hits, single-channel mattes
/// and viewer uploads are counted separately. No document identifiers are retained.
pub fn upload_sources() -> [(&'static str, TransferCount); 9] {
    [
        ("picture", PICTURE.snapshot()),
        ("cpuCanvas", CANVAS_UPLOAD.snapshot()),
        ("shapeLayer", SHAPE.snapshot()),
        ("textLayer", TEXT.snapshot()),
        ("footageLayer", FOOTAGE.snapshot()),
        ("compositionLayer", COMP.snapshot()),
        ("solidLayer", SOLID.snapshot()),
        ("otherLayer", LAYER.snapshot()),
        ("other", OTHER_UPLOAD.snapshot()),
    ]
}

pub(crate) static YUV420: Count = Count::new();
static RGBA32F: Count = Count::new();
static RGBA16F: Count = Count::new();
static RGBA8: Count = Count::new();
static R32F: Count = Count::new();
static OTHER: Count = Count::new();

pub(crate) fn texture(format: wgpu::TextureFormat, len: usize) {
    use wgpu::TextureFormat::*;
    match format {
        Rgba32Float => &RGBA32F,
        Rgba16Float => &RGBA16F,
        Rgba8Unorm | Rgba8UnormSrgb => &RGBA8,
        R32Float => &R32F,
        _ => &OTHER,
    }
    .add(len);
}

/// Every completed texture (including async and single-pixel reads) or
/// packed 4:2:0 read is counted once in this partition.
pub fn readback_formats() -> [(&'static str, ReadbackCount); 6] {
    [
        ("yuv420", YUV420.snapshot()),
        ("rgba32f", RGBA32F.snapshot()),
        ("rgba16f", RGBA16F.snapshot()),
        ("rgba8", RGBA8.snapshot()),
        ("r32f", R32F.snapshot()),
        ("other", OTHER.snapshot()),
    ]
}

pub(crate) static FRAME: Count = Count::new();
pub(crate) static RAM_PREVIEW: Count = Count::new();
pub(crate) static CPU_CANVAS: Count = Count::new();
pub(crate) static CPU_STEP: Count = Count::new();
pub(crate) static EFFECT_CHAIN: Count = Count::new();

/// Caller requesting CPU pixels for a GPU effect chain. Carried by each
/// accelerator handle, so overlapping renders never share a mutable tag.
#[derive(Clone, Copy, Default)]
pub enum ChainCaller {
    /// Auto selected CPU composition for a display frame.
    DisplayAutoCpu,
    /// The display compositor declined this frame, then the CPU handled it.
    DisplayFallback,
    /// CPU preparation inside a GPU display render.
    DisplayGpu,
    #[default]
    Other,
}

static AUTO_CPU: Count = Count::new();
static FALLBACK: Count = Count::new();
static DISPLAY_GPU: Count = Count::new();
static OTHER_CHAIN: Count = Count::new();

impl ChainCaller {
    pub(crate) fn record(self, bytes: usize) {
        match self {
            Self::DisplayAutoCpu => &AUTO_CPU,
            Self::DisplayFallback => &FALLBACK,
            Self::DisplayGpu => &DISPLAY_GPU,
            Self::Other => &OTHER_CHAIN,
        }
        .add(bytes);
    }
}

/// Partition of synchronous effect chain readbacks by caller.
pub fn chain_callers() -> [(&'static str, ReadbackCount); 4] {
    [
        ("displayAutoCpu", AUTO_CPU.snapshot()),
        ("displayFallback", FALLBACK.snapshot()),
        ("displayGpu", DISPLAY_GPU.snapshot()),
        ("other", OTHER_CHAIN.snapshot()),
    ]
}

/// Selected synchronous transfers at renderer boundaries. RAM previews are
/// packed RGBA8. The other categories count RGBA32F images.
pub fn readback_reasons() -> [(&'static str, ReadbackCount); 5] {
    [
        ("compFrame", FRAME.snapshot()),
        ("ramPreviewRgba8", RAM_PREVIEW.snapshot()),
        ("cpuCanvas", CPU_CANVAS.snapshot()),
        ("cpuEffectStep", CPU_STEP.snapshot()),
        ("effectChain", EFFECT_CHAIN.snapshot()),
    ]
}

// Only built-in effect IDs enter the stream. Neither layer labels nor
// plug-in names can grow this table or leak information about the project.
static EFFECTS: OnceLock<BTreeMap<&'static str, Count>> = OnceLock::new();

pub(crate) fn chain(last: Option<&str>, bytes: usize) {
    EFFECT_CHAIN.add(bytes);
    let effects = EFFECTS.get_or_init(|| effectcraft_effects::registry().iter().filter(|s| s.gpu).map(|s| (s.id, Count::new())).collect());
    if let Some(counter) = last.and_then(|id| effects.get(id)) {
        counter.add(bytes);
    }
}

/// The last built-in effect of each chain delivered back to the CPU.
/// A chain with several effects contributes its bytes only once.
pub fn effect_readbacks() -> impl Iterator<Item = (&'static str, ReadbackCount)> {
    EFFECTS.get().into_iter().flat_map(|map| map.iter()).filter_map(|(&id, counter)| {
        let v = counter.snapshot();
        (v.count != 0).then_some((id, v))
    })
}
