// Modified work: ported from Hugging Face `transformers` `models/sam2_video/modeling_sam2_video.py`
// (Sam2VideoModel and Sam2VideoInferenceSession: memory-conditioned single-frame inference,
// memory bank selection, object pointers, propagation; Apache-2.0, Copyright The HuggingFace
// Inc. team) to Rust on candle. See NOTICE.
//! The video tracker: per-object memory banks, prompts on any frame, propagation forwards and
//! backwards with streaming results and cancellation.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use candle_core::{DType, Tensor};
use candle_nn::{Linear, ops::sigmoid};

use crate::decoder::{DecoderOutput, FeedForward};
use crate::gpu::decoder::{Dense, GpuDecoder};
use crate::gpu::encoder::{GpuEncoder, GpuFrame};
use crate::gpu::memattn::{BankFrame, GpuMemoryAttention};
use crate::gpu::memenc::GpuMemoryEncoder;
use crate::gpu::{Buf, Gpu, Map, Post, Resize};
use crate::memattn::MemoryAttention;
use crate::memory::{Memory, MemoryEncoder};
use crate::model::{Encoded, ImageModel};
use crate::neck::ImageFeatures;
use crate::nn::{apply, linear};
use crate::prompt::{INPUT_SIZE, Prompt};
use crate::resize::{antialias_bilinear, bilinear_resize_map};
use crate::weights::Weights;
use crate::{Error, Result};

/// Mask logit used where the object is absent (the reference's `NO_OBJ_SCORE`).
const NO_OBJECT: f32 = -1024.0;
/// Frames of memory the attention looks back over.
const MEMORY_FRAMES: usize = 7;
/// Object pointers kept per query.
const MAX_POINTERS: usize = 16;
/// Conditioning (prompted) frames a frame attends to: the closest ones. The attention's time and score buffer grow with
/// every frame in the bank, and a clip corrected on many frames has many. The reference has the same selection with no
/// limit by default. With [`MEMORY_FRAMES`] this keeps the score buffer under 1 GiB.
const MAX_CONDITIONING: usize = 8;
/// Largest clip the session accepts.
const MAX_FRAMES: usize = 1_000_000;
const GRID: usize = 64;

/// Frames of the clip, already resized to the model input and normalised: `[1, 3, 1024, 1024]`.
pub trait FrameSource {
    fn num_frames(&self) -> usize;
    fn frame(&self, index: usize) -> Result<Tensor>;
}

/// Cooperative cancellation shared with the caller.
#[derive(Clone, Default)]
pub struct Cancel(Arc<AtomicBool>);

impl Cancel {
    pub fn new() -> Cancel {
        Cancel::default()
    }
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ObjectId(pub u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Forward,
    Backward,
}

/// One object's mask on one frame.
#[derive(Clone, Debug, PartialEq)]
pub struct FrameMask {
    pub frame: usize,
    pub object: ObjectId,
    /// Mask logits at 256 x 256 (positive is inside the object); `-1024` everywhere when the
    /// object is absent.
    pub logits: Vec<f32>,
    /// The model's own estimate of the mask quality (0..1).
    pub iou: f32,
    /// Object-presence logit; at or below zero the object is not in the frame.
    pub object_score: f32,
    pub occluded: bool,
}

/// Which device runs the encoder, the decoder, the memory attention, the mask for the memory, the memory encoder and
/// the resize to the frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    /// Candle on the CPU: the reference path.
    Cpu,
    /// wgpu compute on the GPU (any vendor); an error if there is none.
    Gpu,
    /// The GPU when there is a real one and it loads, else the CPU. The environment variable
    /// `EFFECTCRAFT_SAM2_DEVICE` (`cpu`, `gpu` or `auto`) overrides the choice.
    Auto,
}

/// The GPU path: kernels for the backbone, the memory attention, the mask decoder and the memory encoder. A frame's
/// features, its memory and everything in between stay on the GPU. Device failures disable it.
/// Variable-size steps fall back for the affected call. An encoder buffer limit applies to every
/// frame of the fixed-size model, so later frames skip the GPU encoder.
struct GpuParts {
    gpu: Arc<Gpu>,
    encoder: GpuEncoder,
    attention: GpuMemoryAttention,
    memory_encoder: GpuMemoryEncoder,
    decoder: GpuDecoder,
    /// The no-memory embedding `[256]`, added to a conditioning frame's features.
    no_memory: Buf,
    /// The position encoding of the frame's features as tokens `[4096, 256]`, times 0.1 (the memory attention's input).
    current_pos: Buf,
    /// The position encoding of a memory each number of frames away, `[4096, 64]`, uploaded on first use.
    memory_pos: Mutex<HashMap<usize, Buf>>,
    /// Held through encode so two callers cannot repeat the same limit failure.
    encoder_fits: Mutex<bool>,
    ok: AtomicBool,
    adapter: String,
}

/// A frame's features: on the GPU when it encoded the frame, and on the CPU once the CPU path needs them (encoded
/// there, or read back). A read-back frame keeps its GPU copy for the GPU path, so it holds both.
pub(crate) struct FrameFeatures {
    gpu: Option<GpuFrame>,
    cpu: OnceLock<CpuFeatures>,
}

impl FrameFeatures {
    /// Bytes this frame holds now: its GPU copy and its CPU copy, whichever exist.
    fn bytes(&self) -> usize {
        let gpu = self.gpu.as_ref().map_or(0, |f| (f.low.len + f.s0.len + f.s1.len) * 4);
        let cpu = if self.cpu.get().is_some() { FEATURE_BYTES } else { 0 };
        gpu + cpu
    }
}

/// The CPU path's features of a frame (NCHW).
#[derive(Clone)]
struct CpuFeatures {
    /// Lowest-resolution level `[1, 256, 64, 64]` and its position encoding.
    low: Tensor,
    pos: Tensor,
    high: (Tensor, Tensor),
}

impl CpuFeatures {
    fn from_encoded(enc: Encoded) -> Result<CpuFeatures> {
        let (low, pos) = match (enc.features.features.get(2), enc.features.positions.get(2)) {
            (Some(l), Some(p)) => (l.clone(), p.clone()),
            _ => return Err(Error::Compute("vision encoder returned too few levels".into())),
        };
        Ok(CpuFeatures { low, pos, high: enc.high })
    }
}

/// A memory made on the GPU, as kept on the CPU: its features and `pos`, the position table every memory shares.
fn stored_gpu_memory(features: Vec<f32>, pos: &Tensor) -> Result<Memory> {
    Ok(Memory { features: Tensor::from_vec(features, (GRID * GRID, 64), &candle_core::Device::Cpu)?, pos: pos.clone() })
}

/// `[1, C, H, W]` as tokens `[H * W, C]`.
fn tokens(t: &Tensor) -> Result<Tensor> {
    Ok(t.flatten_from(2)?.squeeze(0)?.t()?.contiguous()?)
}

fn values(t: &Tensor) -> Result<Vec<f32>> {
    Ok(t.contiguous()?.flatten_all()?.to_vec1::<f32>()?)
}

fn validate_frame(pixels: &Tensor) -> Result<()> {
    if pixels.dims() != [1, 3, INPUT_SIZE, INPUT_SIZE] || pixels.dtype() != DType::F32 {
        return Err(Error::Input(format!("expected a [1, 3, {INPUT_SIZE}, {INPUT_SIZE}] f32 frame, got {:?} {:?}", pixels.dims(), pixels.dtype())));
    }
    Ok(())
}

fn probability_size(w: usize, h: usize) -> Result<usize> {
    w.checked_mul(h).filter(|n| *n > 0).ok_or_else(|| Error::Input("invalid probability frame size".into()))
}

/// Mask logits `[256 * 256]` as the probability of every pixel of a `w x h` frame, on the CPU.
pub(crate) fn probability_cpu(logits: &[f32], w: usize, h: usize) -> Result<Vec<f32>> {
    let side = 4 * GRID;
    Ok(bilinear_resize_map(logits, 1, (side, side), (h, w), |_, v| ((-v).exp() + 1.0).recip()))
}

/// A GPU step can fail while it prepares or consumes CPU tensors. Only a device failure changes
/// the backend for future work.
enum GpuStepError {
    Host(Error),
    Device(Error),
}

impl From<Error> for GpuStepError {
    fn from(error: Error) -> Self {
        Self::Device(error)
    }
}

/// The index of the largest value (the first of equals); 0 when empty.
fn argmax(v: &[f32]) -> usize {
    v.iter().enumerate().fold((0usize, f32::NEG_INFINITY), |b, (i, x)| if *x > b.1 { (i, *x) } else { b }).0
}

/// The weights of everything the video tracker needs.
pub struct VideoModel {
    gpu: Option<GpuParts>,
    pub image: ImageModel,
    memory_encoder: MemoryEncoder,
    memory_attention: MemoryAttention,
    /// `[4096, 64]` memory position encoding plus the temporal row of a memory `off` frames away (`off` 0: a
    /// conditioning frame), built once: they are the same for every memory and every step.
    memory_pos: Vec<Tensor>,
    no_object_pointer: Tensor,
    pointer_proj: FeedForward,
    pointer_time_proj: Linear,
    /// `mask_downsample`: a 4 x 4 stride-4 convolution taking a mask prompt to the prompt encoder's resolution.
    mask_down: (Tensor, Tensor),
}

impl VideoModel {
    /// On the CPU: the reference path every test compares against.
    pub fn load(w: &Weights) -> Result<VideoModel> {
        VideoModel::load_with(w, Backend::Cpu)
    }

    /// On the GPU when there is one (see [`Backend::Auto`]).
    pub fn load_auto(w: &Weights) -> Result<VideoModel> {
        VideoModel::load_with(w, Backend::Auto)
    }

    pub fn load_with(w: &Weights, backend: Backend) -> Result<VideoModel> {
        let backend = match (backend, std::env::var("EFFECTCRAFT_SAM2_DEVICE").ok().as_deref()) {
            (Backend::Auto, Some("cpu")) => Backend::Cpu,
            (Backend::Auto, Some("gpu")) => Backend::Gpu,
            (b, _) => b,
        };
        let image = ImageModel::load(w)?;
        let gpu = match backend {
            Backend::Cpu => None,
            Backend::Gpu => Some(Self::load_gpu(w, &image)?),
            Backend::Auto => match Self::load_gpu(w, &image) {
                Ok(g) => Some(g),
                Err(e) => {
                    log::info!("SAM 2 runs on the CPU: {e}");
                    None
                }
            },
        };
        let memory_encoder = MemoryEncoder::load(w)?;
        let temporal_pos = w.get("memory_temporal_positional_encoding", &[MEMORY_FRAMES, 1, 1, 64])?.flatten_all()?.to_vec1::<f32>()?;
        let memory_pos = (0..MEMORY_FRAMES)
            .map(|off| {
                // The reference indexes with `offset - 1`, so the conditioning frames (offset 0) use the last row.
                let row = if off == 0 { MEMORY_FRAMES - 1 } else { off - 1 };
                let v = temporal_pos.get(row * 64..(row + 1) * 64).ok_or_else(|| Error::Weights("temporal position table".into()))?;
                Ok(memory_encoder.position().broadcast_add(&Tensor::from_slice(v, (1, 64), &candle_core::Device::Cpu)?)?)
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(VideoModel {
            gpu,
            image,
            memory_encoder,
            memory_attention: MemoryAttention::load(w)?,
            memory_pos,
            no_object_pointer: w.get("no_object_pointer", &[1, 256])?,
            pointer_proj: FeedForward::load(w, "object_pointer_proj", 256, 256, 256, 3, false)?,
            pointer_time_proj: linear(w, "temporal_positional_encoding_projection_layer", 256, 64)?,
            mask_down: (w.get("mask_downsample.weight", &[1, 1, 4, 4])?, w.get("mask_downsample.bias", &[1])?),
        })
    }

    fn load_gpu(w: &Weights, image: &ImageModel) -> Result<GpuParts> {
        let gpu = Gpu::shared()?;
        let current_pos = (tokens(&image.vision.neck.position(GRID, GRID)?)? * 0.1)?;
        Ok(GpuParts {
            encoder: GpuEncoder::load(gpu.clone(), w, image.vision.hiera.clone())?,
            attention: GpuMemoryAttention::load(gpu.clone(), w)?,
            memory_encoder: GpuMemoryEncoder::load(gpu.clone(), w)?,
            decoder: GpuDecoder::load(gpu.clone(), w, &image.prompt.image_positions()?)?,
            no_memory: gpu.upload(&values(image.no_memory())?),
            current_pos: gpu.upload(&values(&current_pos)?),
            memory_pos: Mutex::default(),
            encoder_fits: Mutex::new(true),
            ok: AtomicBool::new(true),
            adapter: gpu.adapter_name().to_string(),
            gpu,
        })
    }

    /// The GPU path, while it works.
    fn gpu_on(&self) -> Option<&GpuParts> {
        self.gpu.as_ref().filter(|g| g.ok.load(Ordering::Relaxed))
    }

    /// The device the heavy parts run on now: the GPU's name, or "CPU".
    pub fn device_name(&self) -> String {
        match &self.gpu {
            Some(g) if g.ok.load(Ordering::Relaxed) => g.adapter.clone(),
            _ => "CPU".to_string(),
        }
    }

    /// Run on the CPU from now on (a GPU that misbehaves, or the user's choice). Weights and results are
    /// unchanged; only the device differs.
    pub fn disable_gpu(&self) {
        if let Some(g) = &self.gpu {
            g.ok.store(false, Ordering::Relaxed);
        }
    }

    pub(crate) fn gpu_failed(&self, what: &str, e: &Error) {
        if let Some(g) = &self.gpu
            && g.ok.swap(false, Ordering::Relaxed)
        {
            log::warn!("SAM 2 {what} failed on the GPU ({e}); the CPU takes over");
        }
    }

    fn try_gpu_encode<T>(&self, encode: impl FnOnce(&GpuEncoder) -> Result<T>) -> Option<T> {
        let g = self.gpu_on()?;
        let mut fits = g.encoder_fits.lock().unwrap_or_else(PoisonError::into_inner);
        if !*fits || !g.ok.load(Ordering::Relaxed) {
            return None;
        }
        match encode(&g.encoder) {
            Ok(frame) => Some(frame),
            Err(Error::Budget(reason)) => {
                *fits = false;
                log::info!("SAM 2 fixed-size encoder on the CPU for this model: {reason}");
                None
            }
            Err(e) => {
                self.gpu_failed("encoding", &e);
                None
            }
        }
    }

    /// Keep a cached frame after the GPU is disabled only if its CPU copy already exists.
    pub(crate) fn retain_usable_features(&self, frame: &mut Arc<FrameFeatures>) -> bool {
        if frame.gpu.is_none() || self.gpu_on().is_some() {
            return true;
        }
        let Some(cpu) = frame.cpu.get().cloned() else { return false };
        *frame = Arc::new(FrameFeatures { gpu: None, cpu: OnceLock::from(cpu) });
        true
    }

    /// Encode a normalised `[1, 3, 1024, 1024]` frame: on the GPU if it is working, the features left there, else on the
    /// CPU.
    pub(crate) fn frame_features(&self, pixels: &Tensor) -> Result<FrameFeatures> {
        validate_frame(pixels)?;
        if let Some(f) = self.try_gpu_encode(|encoder| encoder.encode_frame(pixels)) {
            return Ok(FrameFeatures { gpu: Some(f), cpu: OnceLock::new() });
        }
        let cpu = OnceLock::new();
        let _ = cpu.set(CpuFeatures::from_encoded(self.image.encode(pixels)?)?);
        Ok(FrameFeatures { gpu: None, cpu })
    }

    /// A frame's features on the CPU: kept there, or read back from the GPU while it works, or (when the GPU is off or
    /// cannot give them back) encoded again from `pixels` on the CPU.
    fn cpu_features(&self, f: &FrameFeatures, pixels: impl FnOnce() -> Result<Tensor>) -> Result<CpuFeatures> {
        if let Some(c) = f.cpu.get() {
            return Ok(c.clone());
        }
        if let (Some(gf), Some(g)) = (f.gpu.as_ref(), self.gpu_on()) {
            match self.read_back(g, gf) {
                Ok(c) => {
                    let _ = f.cpu.set(c.clone());
                    return Ok(c);
                }
                Err(e) => self.gpu_failed("reading features back", &e),
            }
        }
        let c = CpuFeatures::from_encoded(self.image.encode(&pixels()?)?)?;
        let _ = f.cpu.set(c.clone());
        Ok(c)
    }

    fn read_back(&self, g: &GpuParts, f: &GpuFrame) -> Result<CpuFeatures> {
        let gpu = &g.gpu;
        let back = {
            let _turn = gpu.exclusive();
            gpu.download_many(&[&f.low, &f.s0, &f.s1])?
        };
        let nchw = |v: &[f32], (h, w): (usize, usize), c: usize| -> Result<Tensor> {
            Ok(Tensor::from_slice(v, (1, h, w, c), &candle_core::Device::Cpu)?.permute((0, 3, 1, 2))?.contiguous()?)
        };
        let [low, s0, s1] = f.sizes;
        match back.as_slice() {
            [l, a, b] => {
                Ok(CpuFeatures { low: nchw(l, low, 256)?, pos: self.image.vision.neck.position(GRID, GRID)?, high: (nchw(a, s0, 32)?, nchw(b, s1, 64)?) })
            }
            _ => Err(Error::Compute("the features' readback is incomplete".into())),
        }
    }

    /// The position encoding of a memory `off` frames away (`off` 0: a conditioning frame), `[4096, 64]`.
    fn memory_position(&self, off: usize) -> Result<Tensor> {
        self.memory_pos.get(off).cloned().ok_or_else(|| Error::Weights("temporal position table".into()))
    }

    /// [`VideoModel::memory_position`] on the GPU.
    fn memory_pos_gpu(&self, g: &GpuParts, off: usize) -> Result<Buf> {
        let mut map = g.memory_pos.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(b) = map.get(&off) {
            return Ok(b.clone());
        }
        let buf = g.gpu.upload(&values(&self.memory_position(off)?)?);
        map.insert(off, buf.clone());
        Ok(buf)
    }

    /// A click on an encoded frame: the probability of every pixel of the `(w, h)` frame, from the mask with the best
    /// predicted IoU. On the GPU the chosen mask is resized to the frame there.
    pub(crate) fn click(
        &self,
        f: &FrameFeatures,
        p: &Prompt,
        multimask: bool,
        (w, h): (usize, usize),
        pixels: impl FnOnce() -> Result<Tensor>,
    ) -> Result<Vec<f32>> {
        let output_len = probability_size(w, h)?;
        let sparse = self.image.prompt.sparse(p)?;
        if let (Some(gf), Some(g)) = (f.gpu.as_ref(), self.gpu_on()) {
            let gpu = &g.gpu;
            let sparse_values = values(&sparse)?;
            let run = || -> std::result::Result<Vec<f32>, GpuStepError> {
                let turn = gpu.exclusive();
                let n = GRID * GRID * 256;
                let image = gpu.zeros(n)?;
                gpu.ew((&gf.low, 0), Some((&g.no_memory, 0, 256)), (&image, 0), n, Post::None)?;
                let decoded = g.decoder.decode(&image, Dense::Empty, &sparse_values, &gf.s0, &gf.s1, multimask)?;
                let best = argmax(&values(&decoded.out.iou).map_err(GpuStepError::Host)?);
                let plane = decoded.planes.get(best).copied().ok_or_else(|| Error::Compute("the decoder returned no such mask".into()))?;
                let side = 4 * GRID;
                let out = match gpu.zeros(output_len) {
                    Ok(out) => out,
                    Err(Error::Budget(reason)) => {
                        log::info!("SAM 2 mask resize on the CPU for this click: {reason}");
                        drop(turn);
                        let logits = best_logits(&decoded.out).map_err(GpuStepError::Host)?;
                        return probability_cpu(&logits, w, h).map_err(GpuStepError::Host);
                    }
                    Err(e) => return Err(e.into()),
                };
                let r = Resize { from: (side, side), to: (h, w), offset: plane * side * side, map: Map::Sigmoid, scale: 1.0, shift: 0.0, constant: None };
                gpu.resize_bilinear(&decoded.masks, &r, &out)?;
                Ok(gpu.download(&out)?)
            };
            match run() {
                Ok(v) => return Ok(v),
                Err(GpuStepError::Host(e)) => return Err(e),
                Err(GpuStepError::Device(Error::Budget(reason))) => log::info!("SAM 2 decoding on the CPU for this click: {reason}"),
                Err(GpuStepError::Device(e)) => self.gpu_failed("decoding", &e),
            }
        }
        let c = self.cpu_features(f, pixels)?;
        let image = c.low.broadcast_add(self.image.no_memory())?;
        let logits = best_logits(&self.image.decode_embedded(&image, &c.high, &sparse, &self.image.prompt.dense_empty()?, multimask)?)?;
        self.probability(&logits, w, h)
    }

    /// Mask logits `[256 * 256]` as the probability of every pixel of a `w x h` frame (bilinear, then sigmoid): on the
    /// GPU if it is working, else on the CPU.
    pub(crate) fn probability(&self, logits: &[f32], w: usize, h: usize) -> Result<Vec<f32>> {
        let output_len = probability_size(w, h)?;
        let side = 4 * GRID;
        if logits.len() != side * side {
            return Err(Error::Input(format!("{} mask logits are not {side} x {side}", logits.len())));
        }
        if let Some(g) = self.gpu_on() {
            let gpu = &g.gpu;
            let run = || -> Result<Vec<f32>> {
                let _turn = gpu.exclusive();
                let out = gpu.zeros(output_len)?;
                let r = Resize { from: (side, side), to: (h, w), offset: 0, map: Map::Sigmoid, scale: 1.0, shift: 0.0, constant: None };
                gpu.resize_bilinear(&gpu.upload(logits), &r, &out)?;
                gpu.download(&out)
            };
            match run() {
                Ok(v) => return Ok(v),
                Err(Error::Budget(reason)) => log::info!("SAM 2 mask resize on the CPU for this frame: {reason}"),
                Err(e) => self.gpu_failed("resizing a mask", &e),
            }
        }
        probability_cpu(logits, w, h)
    }

    /// The mask a step keeps (`[1, 1, 256, 256]`, `-1024` everywhere when the object is absent) and the rest of its
    /// choice: the best mask by predicted IoU of three, or the one of a single-mask output.
    fn choose(&self, out: &DecoderOutput, multimask: bool) -> Result<(Choice, Tensor)> {
        let score = scalar(&out.object_score)?;
        let present = score > 0.0;
        let ious = out.iou.flatten_all()?.to_vec1::<f32>()?;
        let best = if multimask { argmax(&ious) } else { 0 };
        let low = out.masks.narrow(1, best, 1)?;
        let low = if present { low } else { Tensor::full(NO_OBJECT, low.dims(), low.device())? };
        let token = if multimask { out.sam_tokens.narrow(1, best, 1)? } else { out.sam_tokens.narrow(1, 0, 1)? }.squeeze(1)?;
        let pointer = if present { self.pointer_proj.forward(&token)? } else { self.no_object_pointer.clone() };
        Ok((Choice { best, present, score, iou: ious.get(best).copied().unwrap_or(0.0), pointer }, low))
    }

    /// A mask prompt's decode (for the pointer) and memory on the GPU: `dense` is the prompt encoder's embedding of the
    /// mask `[1, 256, 64, 64]`, `high` the scaled mask `[1, 1, 1024, 1024]`.
    fn mask_prompt_gpu(
        &self,
        g: &GpuParts,
        f: &GpuFrame,
        dense: &Tensor,
        high: &Tensor,
        present: bool,
    ) -> std::result::Result<(DecoderOutput, Memory, Option<Buf>), GpuStepError> {
        let gpu = &g.gpu;
        let sparse = self.image.prompt.sparse_none().and_then(|t| values(&t)).map_err(GpuStepError::Host)?;
        let dense = tokens(dense).and_then(|t| values(&t)).map_err(GpuStepError::Host)?;
        let high = values(high).map_err(GpuStepError::Host)?;
        let _turn = gpu.exclusive();
        let dense = gpu.upload(&dense);
        let out = g.decoder.decode(&f.low, Dense::Map(&dense), &sparse, &f.s0, &f.s1, true)?.out;
        let memory = g.memory_encoder.memory(&f.low, &gpu.upload(&high), present)?;
        let host = gpu.download(&memory)?;
        let cpu = stored_gpu_memory(host, self.memory_encoder.position()).map_err(GpuStepError::Host)?;
        Ok((out, cpu, Some(memory)))
    }

    /// Encode a normalised `[1, 3, 1024, 1024]` frame on the GPU if it is working, else on the CPU.
    pub fn encode(&self, pixels: &Tensor) -> Result<Encoded> {
        validate_frame(pixels)?;
        if let Some(f) = self.try_gpu_encode(|encoder| encoder.encode(pixels)) {
            let none = || Tensor::zeros((1, 0, 0, 0), DType::F32, &candle_core::Device::Cpu);
            let pos = self.image.vision.neck.position(GRID, GRID)?;
            let features = ImageFeatures { features: vec![none()?, none()?, f.low], positions: vec![none()?, none()?, pos] };
            return Ok(Encoded { features, high: f.high });
        }
        self.image.encode(pixels)
    }

    /// The memory of a frame (its features and the scaled mask), on the GPU if it is working, else on the CPU.
    fn memorize(&self, features: &Tensor, mask: &Tensor, present: bool) -> Result<Memory> {
        if let Some(g) = self.gpu.as_ref().filter(|g| g.ok.load(Ordering::Relaxed)) {
            match g.memory_encoder.encode(features, mask) {
                Ok(t) => return self.memory_encoder.finish(&t, present),
                Err(Error::Budget(reason)) => log::info!("SAM 2 memory encoding on the CPU for this frame: {reason}"),
                Err(e) => self.gpu_failed("memory encoding", &e),
            }
        }
        self.memory_encoder.memory(features, mask, present)
    }

    /// Memory attention on the GPU if it is working, else on the CPU.
    fn attend(&self, current: &Tensor, current_pos: &Tensor, memory: &Tensor, memory_pos: &Tensor, pointers: usize) -> Result<Tensor> {
        if let Some(g) = self.gpu.as_ref().filter(|g| g.ok.load(Ordering::Relaxed)) {
            match g.attention.forward(current, current_pos, memory, memory_pos, pointers) {
                Ok(t) => return Ok(t),
                Err(Error::Budget(reason)) => log::info!("SAM 2 memory attention on the CPU for this call: {reason}"),
                Err(e) => self.gpu_failed("memory attention", &e),
            }
        }
        self.memory_attention.forward(current, current_pos, memory, memory_pos, pointers)
    }

    pub fn open(path: &Path) -> Result<VideoModel> {
        VideoModel::load(&Weights::open(path)?)
    }
}

/// Whether a prompt asks for three masks (a single click, or nothing on a tracked frame) instead of one.
fn is_multimask(prompt: Option<&Prompt>) -> bool {
    prompt.map_or(0, |p| p.points.len() + 2 * usize::from(p.bbox.is_some())) <= 1
}

/// What a step keeps of the decoder's output.
struct Choice {
    /// The chosen mask in the output.
    best: usize,
    present: bool,
    score: f32,
    iou: f32,
    /// `[1, 256]`
    pointer: Tensor,
}

/// The logits `[256 * 256]` of the mask with the best predicted IoU.
fn best_logits(out: &DecoderOutput) -> Result<Vec<f32>> {
    let best = argmax(&out.iou.flatten_all()?.to_vec1::<f32>()?);
    values(&out.masks.narrow(1, best, 1)?)
}

/// What the tracker keeps for a frame it has processed.
struct FrameOut {
    /// On the CPU always (the CPU path takes over with it after a GPU failure).
    memory: Memory,
    /// The memory features on the GPU, when it made them (counted by [`VideoTracker::state_bytes`] on top of `memory`).
    gpu_memory: Option<Buf>,
    /// `[1, 256]`
    pointer: Tensor,
    /// The mask of a conditioning frame (returned again, unchanged, when propagation passes it).
    result: Option<FrameMask>,
}

impl FrameOut {
    /// `shared` is the position table every memory shares, which no frame counts.
    fn bytes(&self, shared: &Tensor) -> usize {
        let private_pos = usize::from(self.memory.pos.id() != shared.id()) * MEMORY_BYTES;
        let gpu = self.gpu_memory.as_ref().map_or(0, |b| b.len * 4);
        FRAME_BYTES + private_pos + gpu + usize::from(self.result.is_some()) * RESULT_BYTES
    }
}

#[derive(Default)]
struct ObjectState {
    cond: BTreeMap<usize, FrameOut>,
    non_cond: BTreeMap<usize, FrameOut>,
}

/// The `max` conditioning frames to attend to from `frame`, in frame order (the reference's
/// `_select_closest_cond_frames`): the closest before it and the closest at or after it, then the closest of the rest.
fn closest_conditioning<T>(cond: &BTreeMap<usize, T>, frame: usize, max: usize) -> Vec<usize> {
    let sides = [cond.range(..frame).next_back(), cond.range(frame..).next()].map(|s| s.map(|(t, _)| *t));
    let mut chosen: Vec<usize> = cond.keys().copied().collect();
    chosen.sort_by_key(|t| (!sides.contains(&Some(*t)), t.abs_diff(frame)));
    chosen.truncate(max);
    chosen.sort_unstable();
    chosen
}

/// One step of [`VideoTracker::step`].
struct Step<'p> {
    id: ObjectId,
    frame: usize,
    prompt: Option<&'p Prompt>,
    reverse: bool,
    conditioning: bool,
}

/// The memory frames a frame attends to (each with how many frames away it is) and the object pointer tokens `[P * 4, 64]` with
/// their position encoding.
type BankParts<'o> = (Vec<(&'o FrameOut, usize)>, Option<(Tensor, Tensor)>);

/// What a tracker may hold and take. A call that would exceed it stops with [`Error::Budget`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Budget {
    /// Memory banks, results and cached frame features (bytes).
    pub max_state_bytes: usize,
    /// Wall-clock seconds one `propagate` call may take (`None`: no limit).
    pub max_seconds: Option<f64>,
}

impl Default for Budget {
    fn default() -> Budget {
        Budget { max_state_bytes: 2 << 30, max_seconds: None }
    }
}

/// Bytes of either stored memory features or a private position encoding `[4096, 64]`.
const MEMORY_BYTES: usize = GRID * GRID * 64 * 4;
/// Bytes of one stored frame: memory features `[4096, 64]` and the pointer (the position encoding is shared).
const FRAME_BYTES: usize = MEMORY_BYTES + 256 * 4;
/// Bytes of a conditioning frame's kept result (`256 x 256` logits).
const RESULT_BYTES: usize = 4 * GRID * 4 * GRID * 4;
/// Bytes of one frame's neck features on the CPU (lowest level and position, two skip levels). On the GPU a frame holds
/// the same without the position, which every frame shares.
const FEATURE_BYTES: usize = (2 * 256 * GRID * GRID + 32 * 16 * GRID * GRID + 64 * 4 * GRID * GRID) * 4;

pub struct VideoTracker<'a> {
    model: Arc<VideoModel>,
    frames: Box<dyn FrameSource + 'a>,
    objects: BTreeMap<ObjectId, ObjectState>,
    cache: VecDeque<(usize, Arc<FrameFeatures>)>,
    gpu_copies_possible: bool,
    budget: Budget,
    peak: usize,
}

fn sine_embedding_1d(positions: &[f32], dim: usize) -> Result<Tensor> {
    let half = dim / 2;
    let dim_t: Vec<f32> = (0..half).map(|i| 10000f32.powf(2.0 * (i / 2) as f32 / half as f32)).collect();
    let mut out = Vec::with_capacity(positions.len() * dim);
    for p in positions {
        out.extend(dim_t.iter().map(|d| (p / d).sin()));
        out.extend(dim_t.iter().map(|d| (p / d).cos()));
    }
    Ok(Tensor::from_vec(out, (positions.len(), dim), &candle_core::Device::Cpu)?)
}

fn scalar(t: &Tensor) -> Result<f32> {
    Ok(t.flatten_all()?.to_vec1::<f32>()?.first().copied().unwrap_or(0.0))
}

impl<'a> VideoTracker<'a> {
    pub fn new(model: Arc<VideoModel>, frames: Box<dyn FrameSource + 'a>) -> Result<VideoTracker<'a>> {
        let n = frames.num_frames();
        if n == 0 || n > MAX_FRAMES {
            return Err(Error::Input(format!("a clip needs between 1 and {MAX_FRAMES} frames, got {n}")));
        }
        let gpu_copies_possible = model.gpu_on().is_some();
        Ok(VideoTracker { model, frames, objects: BTreeMap::new(), cache: VecDeque::new(), gpu_copies_possible, budget: Budget::default(), peak: 0 })
    }

    pub fn num_frames(&self) -> usize {
        self.frames.num_frames()
    }

    /// Replace the limits (see [`Budget`]).
    pub fn set_budget(&mut self, budget: Budget) {
        self.budget = budget;
    }

    /// Bytes held by this tracker: stored frames, results and cached features on the CPU and GPU.
    /// The position table every memory shares is outside this count.
    pub fn state_bytes(&self) -> usize {
        let shared = self.model.memory_encoder.position();
        let frames: usize = self.objects.values().flat_map(|o| o.cond.values().chain(o.non_cond.values())).map(|f| f.bytes(shared)).sum();
        frames + self.cache.iter().map(|(_, f)| f.bytes()).sum::<usize>()
    }

    /// The most [`VideoTracker::state_bytes`] reached so far.
    pub fn peak_state_bytes(&self) -> usize {
        self.peak
    }

    fn check_budget(&mut self) -> Result<()> {
        let used = self.state_bytes();
        self.peak = self.peak.max(used);
        if used > self.budget.max_state_bytes {
            return Err(Error::Budget(format!("the tracker holds {} MB, over its {} MB limit", used >> 20, self.budget.max_state_bytes >> 20)));
        }
        Ok(())
    }

    /// Forget every object and cached frame (the clip stays).
    pub fn reset(&mut self) {
        self.objects.clear();
        self.cache.clear();
    }

    /// The backend can fail in another tracker sharing this model. Drop each abandoned GPU copy
    /// once, retaining CPU memories and any cached features that have already been read back.
    fn release_disabled_gpu_copies(&mut self) {
        if !self.gpu_copies_possible || self.model.gpu_on().is_some() {
            return;
        }
        self.gpu_copies_possible = false;
        for out in self.objects.values_mut().flat_map(|o| o.cond.values_mut().chain(o.non_cond.values_mut())) {
            out.gpu_memory = None;
        }
        self.cache.retain_mut(|(_, f)| self.model.retain_usable_features(f));
    }

    /// Keep a cache miss's pixels through its first GPU attempt so the CPU can retry without refetching.
    fn features(&mut self, frame: usize) -> Result<(Arc<FrameFeatures>, Option<Tensor>)> {
        self.release_disabled_gpu_copies();
        if let Some((_, f)) = self.cache.iter().find(|(i, _)| *i == frame) {
            return Ok((f.clone(), None));
        }
        let pixels = self.frames.frame(frame)?;
        let features = self.model.frame_features(&pixels);
        self.release_disabled_gpu_copies();
        let f = Arc::new(features?);
        if self.gpu_copies_possible || f.gpu.is_none() {
            self.cache_features(frame, f.clone());
        }
        let pixels = f.gpu.is_some().then_some(pixels);
        Ok((f, pixels))
    }

    fn cache_features(&mut self, frame: usize, features: Arc<FrameFeatures>) {
        self.cache.push_back((frame, features));
        while self.cache.len() > 2 {
            self.cache.pop_front();
        }
    }

    fn cpu_features(&mut self, frame: usize, features: Arc<FrameFeatures>, pixels: Option<Tensor>) -> Result<CpuFeatures> {
        let cpu = self.model.cpu_features(&features, || pixels.map_or_else(|| self.frames.frame(frame), Ok));
        drop(features);
        self.release_disabled_gpu_copies();
        let cpu = cpu?;
        // Disabling the GPU can evict this frame before its CPU features exist.
        if !self.gpu_copies_possible && !self.cache.iter().any(|(i, _)| *i == frame) {
            self.cache_features(frame, Arc::new(FrameFeatures { gpu: None, cpu: OnceLock::from(cpu.clone()) }));
        }
        Ok(cpu)
    }

    /// The memory bank for `frame`: memory frames and object pointers with their position
    /// encodings, plus how many trailing tokens are pointers.
    fn memory_bank(&self, obj: &ObjectState, frame: usize, reverse: bool) -> Result<(Tensor, Tensor, usize)> {
        let (frames, pointers) = self.bank_parts(obj, frame, reverse)?;
        let (mut feats, mut poss) = (vec![], vec![]);
        for (out, off) in frames {
            feats.push(out.memory.features.clone());
            poss.push(self.model.memory_position(off)?);
        }
        let mut n_pointer_tokens = 0;
        if let Some((tokens, pe)) = pointers {
            n_pointer_tokens = tokens.dim(0)?;
            feats.push(tokens);
            poss.push(pe);
        }
        if feats.is_empty() {
            return Err(Error::Input("the object has no conditioning frame; add a prompt first".into()));
        }
        Ok((Tensor::cat(&feats, 0)?, Tensor::cat(&poss, 0)?, n_pointer_tokens))
    }

    /// What [`VideoTracker::memory_bank`] is made of: the memory frames with how many frames away they are (0: a
    /// conditioning frame), and the pointers.
    fn bank_parts<'o>(&self, obj: &'o ObjectState, frame: usize, reverse: bool) -> Result<BankParts<'o>> {
        let chosen = closest_conditioning(&obj.cond, frame, MAX_CONDITIONING);
        let cond = || chosen.iter().filter_map(|t| obj.cond.get(t).map(|out| (*t, out)));
        // A prompted frame that was not chosen still counts as a recent frame.
        let recent = |t: usize| obj.non_cond.get(&t).or_else(|| obj.cond.get(&t).filter(|_| !chosen.contains(&t)));
        let mut frames: Vec<(&FrameOut, usize)> = cond().map(|(_, out)| (out, 0)).collect();
        for off in (1..MEMORY_FRAMES).rev() {
            let prev = if reverse { frame.checked_add(off) } else { frame.checked_sub(off) };
            if let Some(out) = prev.and_then(recent) {
                frames.push((out, off));
            }
        }
        // Object pointers: the chosen conditioning frames on the already-tracked side, then recent frames.
        let n_frames = self.frames.num_frames();
        let max_ptrs = n_frames.min(MAX_POINTERS);
        let (mut offsets, mut pointers): (Vec<f32>, Vec<Tensor>) = (vec![], vec![]);
        let sign = if reverse { -1.0f32 } else { 1.0 };
        for (t, out) in cond() {
            if if reverse { t >= frame } else { t <= frame } {
                offsets.push((frame as f32 - t as f32) * sign);
                pointers.push(out.pointer.clone());
            }
        }
        for off in 1..max_ptrs {
            let r = if reverse { frame.checked_add(off) } else { frame.checked_sub(off) };
            let Some(r) = r.filter(|r| *r < n_frames) else { break };
            if let Some(out) = recent(r) {
                offsets.push(off as f32);
                pointers.push(out.pointer.clone());
            }
        }
        let mut tokens = None;
        if !pointers.is_empty() {
            let max_diff = (max_ptrs.saturating_sub(1)).max(1) as f32;
            let norm: Vec<f32> = offsets.iter().map(|o| o / max_diff).collect();
            let pe = apply(&self.model.pointer_time_proj, &sine_embedding_1d(&norm, 256)?)?;
            let ptrs = Tensor::cat(&pointers, 0)?; // [P, 256]
            let p = ptrs.dim(0)?;
            let pe = pe.unsqueeze(1)?.broadcast_as((p, 4, 64))?.reshape((p * 4, 64))?;
            tokens = Some((ptrs.reshape((p * 4, 64))?, pe.contiguous()?));
        }
        Ok((frames, tokens))
    }

    /// Run the model on one frame for one object and store the result.
    fn step(&mut self, id: ObjectId, frame: usize, prompt: Option<&Prompt>, reverse: bool, conditioning: bool) -> Result<FrameMask> {
        // EFFECTCRAFT_SAM2_PROFILE=1 prints where a frame's time goes (stderr).
        let profile = std::env::var_os("EFFECTCRAFT_SAM2_PROFILE").is_some();
        let mut lap = std::time::Instant::now();
        let mut mark = |what: &str| {
            if profile {
                eprintln!("sam2 frame {frame}: {what} {:.0} ms", lap.elapsed().as_secs_f64() * 1e3);
            }
            lap = std::time::Instant::now();
        };
        let (feats, pixels) = self.features(frame)?;
        mark("encode");
        let model = self.model.clone();
        let s = Step { id, frame, prompt, reverse, conditioning };
        if let (Some(gf), Some(g)) = (feats.gpu.as_ref(), model.gpu_on()) {
            match self.step_gpu(g, gf, &s, &mut mark) {
                Ok((result, entry)) => return self.store(&s, result, entry),
                Err(GpuStepError::Host(e)) => return Err(e),
                Err(GpuStepError::Device(Error::Budget(reason))) => log::info!("SAM 2 tracking on the CPU for this frame: {reason}"),
                Err(GpuStepError::Device(e)) => {
                    model.gpu_failed("tracking", &e);
                    self.release_disabled_gpu_copies();
                }
            }
        }
        let feats = self.cpu_features(frame, feats, pixels)?;
        let conditioned = if conditioning {
            feats.low.broadcast_add(model.image.no_memory())?
        } else {
            let obj = self.objects.get(&id).ok_or_else(|| Error::Input("unknown object".into()))?;
            let (mem, mem_pos, n_ptr) = self.memory_bank(obj, frame, reverse)?;
            let out = model.attend(&tokens(&feats.low)?, &tokens(&feats.pos)?, &mem, &mem_pos, n_ptr)?;
            out.t()?.contiguous()?.reshape((1, 256, GRID, GRID))?
        };
        mark("memory attention");
        let multimask = is_multimask(prompt);
        let sparse = match prompt {
            Some(p) => model.image.prompt.sparse(p)?,
            None => model.image.prompt.sparse_none()?,
        };
        let dense = model.image.prompt.dense_empty()?;
        let out = model.image.decode_embedded(&conditioned, &feats.high, &sparse, &dense, multimask)?;

        mark("decoder");
        let (choice, low) = model.choose(&out, multimask)?;
        let high = low.upsample_bilinear2d(INPUT_SIZE, INPUT_SIZE, false)?;
        let for_memory = if prompt.is_some() { high.gt(0f32)?.to_dtype(DType::F32)? } else { sigmoid(&high)? };
        let for_memory = ((for_memory * 20.0)? - 10.0)?;
        mark("upsample and mask");
        let memory = model.memorize(&feats.low, &for_memory, choice.present)?;
        mark("memory encoder");

        let result = FrameMask { frame, object: id, logits: values(&low)?, iou: choice.iou, object_score: choice.score, occluded: !choice.present };
        let entry = FrameOut { memory, gpu_memory: None, pointer: choice.pointer, result: conditioning.then(|| result.clone()) };
        self.store(&s, result, entry)
    }

    /// [`VideoTracker::step`] on the GPU: the memory attention, the decoder, the mask for the memory and the memory
    /// encoder run there on the frame's features, which stay there; the decoder's outputs and the new memory come back
    /// (the memory so that the CPU path can take over with it after a GPU failure).
    fn step_gpu(&self, g: &GpuParts, gf: &GpuFrame, s: &Step<'_>, mark: &mut dyn FnMut(&str)) -> std::result::Result<(FrameMask, FrameOut), GpuStepError> {
        let model = &self.model;
        let multimask = is_multimask(s.prompt);
        let sparse = match s.prompt {
            Some(p) => model.image.prompt.sparse(p),
            None => model.image.prompt.sparse_none(),
        }
        .and_then(|t| values(&t))
        .map_err(GpuStepError::Host)?;
        // the memory bank's parts, gathered before the GPU is taken
        let parts = if s.conditioning {
            None
        } else {
            let obj = self.objects.get(&s.id).ok_or_else(|| GpuStepError::Host(Error::Input("unknown object".into())))?;
            let (frames, pointers) = self.bank_parts(obj, s.frame, s.reverse).map_err(GpuStepError::Host)?;
            let pointer_rows = pointers.as_ref().map(|(tokens, _)| tokens.dim(0)).transpose().map_err(|e| GpuStepError::Host(e.into()))?.unwrap_or(0);
            g.attention.check_score_size(frames.len() * GRID * GRID + pointer_rows)?;
            let pointers = match pointers {
                Some((t, pe)) => {
                    let key = (&t + &pe).map_err(|e| GpuStepError::Host(e.into()))?;
                    Some((values(&t).map_err(GpuStepError::Host)?, values(&key).map_err(GpuStepError::Host)?))
                }
                None => None,
            };
            let pos = frames.iter().map(|(_, off)| model.memory_pos_gpu(g, *off)).collect::<Result<Vec<_>>>().map_err(GpuStepError::Host)?;
            Some((frames, pos, pointers))
        };
        let gpu = &g.gpu;
        let _turn = gpu.exclusive();
        let n = GRID * GRID * 256;
        let image = match &parts {
            None => {
                let x = gpu.zeros(n)?;
                gpu.ew((&gf.low, 0), Some((&g.no_memory, 0, 256)), (&x, 0), n, Post::None)?;
                x
            }
            Some((frames, pos, pointers)) => {
                // frames whose memory was made on the CPU (a budget fallback) are uploaded
                let features = frames
                    .iter()
                    .map(|(out, _)| match &out.gpu_memory {
                        Some(b) => Ok(b.clone()),
                        None => Ok(gpu.upload(&values(&out.memory.features)?)),
                    })
                    .collect::<Result<Vec<_>>>()
                    .map_err(GpuStepError::Host)?;
                let bank: Vec<BankFrame<'_>> = features.iter().zip(pos).map(|(features, pos)| BankFrame { features, pos }).collect();
                g.attention.forward_bank(&gf.low, &g.current_pos, &bank, pointers.as_ref().map(|(t, k)| (t.as_slice(), k.as_slice())))?
            }
        };
        let decoded = g.decoder.decode(&image, Dense::Empty, &sparse, &gf.s0, &gf.s1, multimask)?;
        mark("memory attention and decoder");
        let (choice, low) = model.choose(&decoded.out, multimask).map_err(GpuStepError::Host)?;
        let plane = decoded.planes.get(choice.best).copied().ok_or_else(|| Error::Compute("the decoder returned no such mask".into()))?;
        // the mask for the memory: 256 -> 1024, the clicked frame's thresholded, a tracked frame's through a sigmoid, 20 m - 10
        let side = 4 * GRID;
        let mask = gpu.zeros(INPUT_SIZE * INPUT_SIZE)?;
        let resize = Resize {
            from: (side, side),
            to: (INPUT_SIZE, INPUT_SIZE),
            offset: plane * side * side,
            map: if s.prompt.is_some() { Map::Positive } else { Map::Sigmoid },
            scale: 20.0,
            shift: -10.0,
            constant: (!choice.present).then_some(NO_OBJECT),
        };
        gpu.resize_bilinear(&decoded.masks, &resize, &mask)?;
        let memory = g.memory_encoder.memory(&gf.low, &mask, choice.present)?;
        let host = gpu.download(&memory)?;
        mark("upsample, mask and memory encoder");
        let result = FrameMask {
            frame: s.frame,
            object: s.id,
            logits: values(&low).map_err(GpuStepError::Host)?,
            iou: choice.iou,
            object_score: choice.score,
            occluded: !choice.present,
        };
        let memory_cpu = stored_gpu_memory(host, model.memory_encoder.position()).map_err(GpuStepError::Host)?;
        let entry = FrameOut { memory: memory_cpu, gpu_memory: Some(memory), pointer: choice.pointer, result: s.conditioning.then(|| result.clone()) };
        Ok((result, entry))
    }

    /// Keep a frame's result as a conditioning or a tracked frame.
    fn store(&mut self, s: &Step<'_>, result: FrameMask, mut entry: FrameOut) -> Result<FrameMask> {
        self.release_disabled_gpu_copies();
        if !self.gpu_copies_possible {
            entry.gpu_memory = None;
        }
        let state = self.objects.entry(s.id).or_default();
        if s.conditioning {
            state.non_cond.remove(&s.frame);
            state.cond.insert(s.frame, entry);
        } else {
            state.non_cond.insert(s.frame, entry);
            Self::prune(state, s.frame);
        }
        self.check_budget()?;
        Ok(result)
    }

    /// Drop memories that no later frame in either direction can still look at.
    fn prune(state: &mut ObjectState, frame: usize) {
        let keep = |f: usize, cond: &BTreeMap<usize, FrameOut>| f.abs_diff(frame) <= MAX_POINTERS || cond.keys().any(|c| f.abs_diff(*c) <= MEMORY_FRAMES);
        let doomed: Vec<usize> = state.non_cond.keys().copied().filter(|f| !keep(*f, &state.cond)).collect();
        for f in doomed {
            state.non_cond.remove(&f);
        }
    }

    fn check_frame(&self, frame: usize) -> Result<()> {
        if frame >= self.frames.num_frames() {
            return Err(Error::Input(format!("frame {frame} is outside the clip of {} frames", self.frames.num_frames())));
        }
        Ok(())
    }

    /// Prompt an object on a frame (clicks and/or a box). The frame becomes one of the object's
    /// conditioning frames when it has not been tracked yet; the mask comes back at once.
    pub fn prompt(&mut self, frame: usize, object: ObjectId, prompt: &Prompt) -> Result<FrameMask> {
        self.check_frame(frame)?;
        prompt.validate()?;
        if prompt.points.is_empty() && prompt.bbox.is_none() {
            return Err(Error::Input("a prompt needs at least one point or a box".into()));
        }
        let tracked = self.objects.get(&object).is_some_and(|o| o.non_cond.contains_key(&frame));
        if tracked {
            // A correction on a tracked frame is conditioned on the memory like any tracked frame.
            let reverse = false;
            return self.step(object, frame, Some(prompt), reverse, false);
        }
        self.objects.entry(object).or_default();
        self.step(object, frame, Some(prompt), false, true)
    }

    /// Prompt an object on a frame with a mask: `[1, 1, 1024, 1024]` of 0 and 1 (see
    /// [`crate::resize::mask_to_model`]). The mask becomes the frame's output as it is (no decode of
    /// the mask itself); the decoder only makes the object pointer. Like a click prompt, the frame is a
    /// conditioning frame unless it has been tracked already.
    pub fn prompt_mask(&mut self, frame: usize, object: ObjectId, mask: &Tensor) -> Result<FrameMask> {
        self.check_frame(frame)?;
        if mask.dims() != [1, 1, INPUT_SIZE, INPUT_SIZE] {
            return Err(Error::Input(format!("a mask prompt must be [1, 1, {INPUT_SIZE}, {INPUT_SIZE}], got {:?}", mask.dims())));
        }
        let values = mask.flatten_all()?.to_vec1::<f32>()?;
        if values.iter().any(|v| !v.is_finite()) {
            return Err(Error::Input("a mask prompt must be finite".into()));
        }
        let tracked = self.objects.get(&object).is_some_and(|o| o.non_cond.contains_key(&frame));
        self.objects.entry(object).or_default();
        self.step_mask(object, frame, mask, &values, !tracked)
    }

    /// The reference's `_use_mask_as_output`: the mask is the output, the decoder makes the pointer.
    fn step_mask(&mut self, id: ObjectId, frame: usize, mask: &Tensor, values: &[f32], conditioning: bool) -> Result<FrameMask> {
        let (feats, pixels) = self.features(frame)?;
        let model = self.model.clone();
        let present = values.iter().any(|v| *v > 0.0);
        let high = ((mask * 20.0)? - 10.0)?;
        let low = antialias_bilinear(&high.flatten_all()?.to_vec1::<f32>()?, (INPUT_SIZE, INPUT_SIZE), (4 * GRID, 4 * GRID))?;
        // The pointer: the decoder with the mask as its dense prompt and no clicks, on the frame's features
        // without the no-memory embedding.
        let down = mask.conv2d(&model.mask_down.0, 0, 4, 1, 1)?.broadcast_add(&model.mask_down.1.reshape((1, 1, 1, 1))?)?;
        let dense = model.image.prompt.dense_mask(&down)?;
        let mut done = None;
        if let (Some(gf), Some(g)) = (feats.gpu.as_ref(), model.gpu_on()) {
            match model.mask_prompt_gpu(g, gf, &dense, &high, present) {
                Ok(d) => done = Some(d),
                Err(GpuStepError::Host(e)) => return Err(e),
                Err(GpuStepError::Device(Error::Budget(reason))) => log::info!("SAM 2 mask prompt on the CPU: {reason}"),
                Err(GpuStepError::Device(e)) => {
                    model.gpu_failed("a mask prompt", &e);
                    self.release_disabled_gpu_copies();
                }
            }
        }
        let (out, memory, gpu_memory) = match done {
            Some(d) => d,
            None => {
                let feats = self.cpu_features(frame, feats, pixels)?;
                let out = model.image.decode_embedded(&feats.low, &feats.high, &model.image.prompt.sparse_none()?, &dense, true)?;
                (out, model.memorize(&feats.low, &high, present)?, None)
            }
        };
        let ious = out.iou.flatten_all()?.to_vec1::<f32>()?;
        let token = out.sam_tokens.narrow(1, argmax(&ious), 1)?.squeeze(1)?;
        let decoder_present = scalar(&out.object_score)? > 0.0;
        let pointer = if decoder_present { model.pointer_proj.forward(&token)? } else { model.no_object_pointer.clone() };
        let pointer = if present { pointer } else { model.no_object_pointer.clone() };
        let score = if present { 10.0 } else { -10.0 };
        let result = FrameMask { frame, object: id, logits: low, iou: 1.0, object_score: score, occluded: !present };
        let entry = FrameOut { memory, gpu_memory, pointer, result: conditioning.then(|| result.clone()) };
        self.store(&Step { id, frame, prompt: None, reverse: false, conditioning }, result, entry)
    }

    /// Track every object from `start` through `max_frames` frames (the rest of the clip when
    /// `None`) in `direction`, calling `out` for each object on each frame as it is finished.
    pub fn propagate(&mut self, start: usize, direction: Direction, max_frames: Option<usize>, cancel: &Cancel, out: &mut dyn FnMut(FrameMask)) -> Result<()> {
        self.propagate_objects(None, start, direction, max_frames, cancel, out)
    }

    /// [`VideoTracker::propagate`] for the listed objects only (`None`: every prompted object).
    pub fn propagate_objects(
        &mut self,
        only: Option<&[ObjectId]>,
        start: usize,
        direction: Direction,
        max_frames: Option<usize>,
        cancel: &Cancel,
        out: &mut dyn FnMut(FrameMask),
    ) -> Result<()> {
        self.check_frame(start)?;
        let n = self.frames.num_frames();
        let reverse = direction == Direction::Backward;
        let span = max_frames.unwrap_or(n).min(n);
        let ids: Vec<ObjectId> = self.objects.iter().filter(|(id, o)| !o.cond.is_empty() && only.is_none_or(|l| l.contains(id))).map(|(id, _)| *id).collect();
        if ids.is_empty() {
            return Err(Error::Input("no object has been prompted".into()));
        }
        let started = std::time::Instant::now();
        for k in 0..=span {
            let frame = if reverse { start.checked_sub(k) } else { Some(start + k).filter(|f| *f < n) };
            let Some(frame) = frame else { break };
            for id in &ids {
                if cancel.is_cancelled() {
                    return Err(Error::Cancelled);
                }
                if let Some(limit) = self.budget.max_seconds.filter(|l| started.elapsed().as_secs_f64() > *l) {
                    return Err(Error::Budget(format!("tracking took more than {limit} s")));
                }
                let mask = self.mask_at(*id, frame, reverse)?;
                out(mask);
            }
        }
        Ok(())
    }

    /// Object `id` on `frame`: the result stored with its prompt there, else the tracker's step.
    fn mask_at(&mut self, id: ObjectId, frame: usize, reverse: bool) -> Result<FrameMask> {
        let stored = self.objects.get(&id).and_then(|o| o.cond.get(&frame)).and_then(|o| o.result.clone());
        match stored {
            Some(m) => Ok(m),
            None => self.step(id, frame, None, reverse, false),
        }
    }

    /// Track every listed object from its own prompted frame (`starts`: object, frame) in one pass
    /// in `direction`, frame by frame with all the objects that have started: a frame is finished
    /// for all of them before the next begins, so a caller that assembles the objects of a frame
    /// does not hold frames waiting for a pass that has not got there. A backward pass leaves out
    /// each object's own start frame (the forward pass reported it).
    pub fn propagate_each(&mut self, starts: &[(ObjectId, usize)], direction: Direction, cancel: &Cancel, out: &mut dyn FnMut(FrameMask)) -> Result<()> {
        let n = self.frames.num_frames();
        for (id, start) in starts {
            self.check_frame(*start)?;
            if self.objects.get(id).is_none_or(|o| o.cond.is_empty()) {
                return Err(Error::Input("no object has been prompted".into()));
            }
        }
        if starts.is_empty() {
            return Err(Error::Input("no object has been prompted".into()));
        }
        let reverse = direction == Direction::Backward;
        let started = std::time::Instant::now();
        for (id, frame) in pass_order(starts, n, reverse) {
            if cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            if let Some(limit) = self.budget.max_seconds.filter(|l| started.elapsed().as_secs_f64() > *l) {
                return Err(Error::Budget(format!("tracking took more than {limit} s")));
            }
            let mask = self.mask_at(id, frame, reverse)?;
            out(mask);
        }
        Ok(())
    }
}

/// The (object, frame) steps of [`VideoTracker::propagate_each`], in order: frame by frame from the
/// first start (the last, backwards), each frame for the objects whose pass has reached it.
fn pass_order(starts: &[(ObjectId, usize)], frames: usize, reverse: bool) -> impl Iterator<Item = (ObjectId, usize)> + '_ {
    let first = if reverse { starts.iter().map(|s| s.1).max() } else { starts.iter().map(|s| s.1).min() };
    let span = match first {
        Some(f) if reverse => f + 1,
        Some(f) => frames.saturating_sub(f),
        None => 0,
    };
    (0..span).flat_map(move |k| {
        let frame = if reverse { first.unwrap_or(0).saturating_sub(k) } else { first.unwrap_or(0) + k };
        starts.iter().filter_map(move |(id, start)| {
            let reached = if reverse { *start > frame } else { *start <= frame };
            reached.then_some((*id, frame))
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Most values of `got` within `tol` of `want` (relative to the larger peak): a mask pixel within rounding of zero
    /// may be thresholded differently on the two devices and move a few values of a memory, nothing more.
    fn assert_mostly_close(got: &[f32], want: &[f32], tol: f32, what: &str) {
        assert_eq!(got.len(), want.len(), "{what}: length");
        // one infinite value would make the peak, and so the tolerance, infinite and hide every other difference
        assert!(got.iter().chain(want).all(|v| v.is_finite()), "{what}: a value is not finite");
        let peak = want.iter().chain(got).fold(1e-3f32, |m, v| m.max(v.abs()));
        let off = got.iter().zip(want).filter(|(a, b)| (*a - *b).abs() > tol * peak).count();
        assert!(off <= got.len() / 1000, "{what}: {off} of {} values differ by more than {tol} of the peak {peak}", got.len());
    }

    /// One infinite value must not widen the tolerance until every other difference passes.
    #[test]
    #[should_panic(expected = "not finite")]
    fn a_non_finite_value_is_not_close() {
        let want = vec![0.0f32; 1000];
        let mut got = vec![5.0f32; 1000];
        got[0] = f32::INFINITY;
        assert_mostly_close(&got, &want, 1e-3, "all but one value far off");
    }

    #[test]
    fn a_stored_frame_counts_a_private_position_but_not_the_shared_table() {
        let zeros = |rows, cols| Tensor::zeros((rows, cols), DType::F32, &candle_core::Device::Cpu).unwrap();
        let table = zeros(GRID * GRID, 64);
        let mut frame =
            FrameOut { memory: Memory { features: zeros(GRID * GRID, 64), pos: table.clone() }, gpu_memory: None, pointer: zeros(1, 256), result: None };
        let shared = frame.bytes(&table);
        // 4096 x 64 features and 256 pointer values, four bytes each
        assert_eq!(shared, (GRID * GRID * 64 + 256) * 4);
        frame.memory.pos = zeros(GRID * GRID, 64);
        assert_eq!(frame.bytes(&table) - shared, MEMORY_BYTES);
    }

    struct NoFrames(usize);
    impl FrameSource for NoFrames {
        fn num_frames(&self) -> usize {
            self.0
        }
        fn frame(&self, _: usize) -> Result<Tensor> {
            Err(Error::Input("the test gives the tracker every frame's features".into()))
        }
    }

    /// One clip on the GPU path and on the CPU path, from the same encoded frames: a click on frame 0, then tracked
    /// frames with their temporal rows and object pointers, a second object prompted on frame 1 with a populated or
    /// empty mask, and a click and a tracked result resized to the frame. Returns the GPU and CPU results, in order.
    fn gpu_and_cpu_clip(w: &Weights, frames: usize, present: bool) -> [(Vec<FrameMask>, VideoTracker<'static>); 2] {
        use crate::gpu::tests::noise;
        // the caller found a GPU, so a model that does not load on it is a failure, not a reason to skip
        let gpu_model = VideoModel::load_with(w, Backend::Gpu).unwrap_or_else(|e| panic!("the model does not load on the GPU: {e}"));
        let (gpu_model, cpu_model) = (Arc::new(gpu_model), Arc::new(VideoModel::load_with(w, Backend::Cpu).unwrap()));
        let g = gpu_model.gpu_on().unwrap();
        let mut trackers = [gpu_model.clone(), cpu_model.clone()].map(|m| VideoTracker::new(m, Box::new(NoFrames(frames))).unwrap());
        for i in 0..frames {
            let pixels =
                Tensor::from_vec(noise(3 * INPUT_SIZE * INPUT_SIZE, 200 + i as u32), (1, 3, INPUT_SIZE, INPUT_SIZE), &candle_core::Device::Cpu).unwrap();
            let on_gpu = gpu_model.frame_features(&pixels).unwrap();
            let cpu = OnceLock::new();
            let _ = cpu.set(gpu_model.read_back(g, on_gpu.gpu.as_ref().unwrap()).unwrap());
            trackers[0].cache.push_back((i, Arc::new(on_gpu)));
            trackers[1].cache.push_back((i, Arc::new(FrameFeatures { gpu: None, cpu })));
        }
        let click = Prompt { points: vec![([400.0, 500.0], true)], bbox: None };
        let disc: Vec<f32> = (0..INPUT_SIZE * INPUT_SIZE)
            .map(|p| f32::from(present && ((p % INPUT_SIZE) as f32 - 600.0).hypot((p / INPUT_SIZE) as f32 - 400.0) < 150.0))
            .collect();
        let disc = Tensor::from_vec(disc, (1, 1, INPUT_SIZE, INPUT_SIZE), &candle_core::Device::Cpu).unwrap();
        trackers.map(|mut t| {
            let mut got = vec![t.prompt(0, ObjectId(1), &click).unwrap()];
            t.propagate_objects(Some(&[ObjectId(1)]), 0, Direction::Forward, Some(frames - 1), &Cancel::new(), &mut |m| got.push(m)).unwrap();
            got.push(t.prompt_mask(1, ObjectId(2), &disc).unwrap());
            // A click as the mask model makes it, resized to a 300 × 200 frame.
            let f = t.cache.iter().find(|(i, _)| *i == 0).map(|(_, f)| f.clone()).unwrap();
            let none = || Err(Error::Input("no frame".into()));
            let prob = t.model.click(&f, &click, true, (300, 200), none).unwrap();
            got.push(FrameMask { frame: 0, object: ObjectId(9), logits: prob, iou: 0.0, object_score: 0.0, occluded: false });
            // A tracked frame's mask resized to the frame, as the tracker hands it to the host.
            let prob = t.model.probability(&got[2].logits, 300, 200).unwrap();
            got.push(FrameMask { frame: 1, object: ObjectId(10), logits: prob, iou: 0.0, object_score: 0.0, occluded: false });
            (got, t)
        })
    }

    fn compare_clips(clips: &[(Vec<FrameMask>, VideoTracker<'static>); 2], what: &str) {
        let [(gpu, tg), (cpu, tc)] = clips;
        assert_eq!(gpu.len(), cpu.len());
        for (a, b) in gpu.iter().zip(cpu) {
            let at = format!("{what}: object {} on frame {}", b.object.0, b.frame);
            assert_eq!((a.frame, a.object, a.occluded), (b.frame, b.object, b.occluded), "{at}");
            assert!((a.object_score - b.object_score).abs() <= 1e-3 * (1.0 + b.object_score.abs()), "{at}: score {} / {}", a.object_score, b.object_score);
            assert!((a.iou - b.iou).abs() <= 1e-3, "{at}: IoU {} / {}", a.iou, b.iou);
            assert_mostly_close(&a.logits, &b.logits, 1e-3, &format!("{at}: logits"));
        }
        // The GPU path holds a copy of each memory's features (4096 x 64 f32) on top of what the CPU path holds.
        let held = |t: &VideoTracker<'_>| t.state_bytes() - t.cache.iter().map(|(_, f)| f.bytes()).sum::<usize>();
        let memories: usize = tg.objects.values().map(|o| o.cond.len() + o.non_cond.len()).sum();
        assert_eq!(held(tg), held(tc) + memories * GRID * GRID * 64 * 4, "{what}: bytes held");
        // the memories and pointers each tracker keeps
        for (id, og) in &tg.objects {
            let oc = &tc.objects[id];
            for (kind, mg, mc) in [("conditioning", &og.cond, &oc.cond), ("tracked", &og.non_cond, &oc.non_cond)] {
                assert_eq!(mg.keys().collect::<Vec<_>>(), mc.keys().collect::<Vec<_>>(), "{what}: {kind} frames of object {}", id.0);
                for (f, a) in mg {
                    let b = &mc[f];
                    let at = format!("{what}: {kind} frame {f} of object {}", id.0);
                    assert!(a.gpu_memory.is_some() && b.gpu_memory.is_none(), "{at}: made on the GPU and on the CPU");
                    assert_mostly_close(&values(&a.memory.features).unwrap(), &values(&b.memory.features).unwrap(), 2e-2, &format!("{at}: memory"));
                    assert_mostly_close(&values(&a.pointer).unwrap(), &values(&b.pointer).unwrap(), 1e-3, &format!("{at}: pointer"));
                }
            }
        }
    }

    /// Random weights of the Tiny model for every tensor the video model asks for.
    fn tiny_weights() -> std::collections::HashMap<String, Tensor> {
        // the size is read from the patch embedding's width (96: Tiny), which the loader does not ask for by name
        let tiny = std::collections::HashMap::from([(
            "vision_encoder.backbone.patch_embed.projection.weight".to_string(),
            Tensor::from_vec(crate::gpu::tests::noise(96 * 147, 300).iter().map(|v| v * 0.05).collect(), (96, 3, 7, 7), &candle_core::Device::Cpu).unwrap(),
        )]);
        crate::gpu::tests::random_map(tiny, |w| VideoModel::load_with(w, Backend::Cpu).map(|_| ()))
    }

    /// A GPU model, its input pixels and a frame it encoded there. The caller found a GPU, so a model that does not load on it fails.
    fn encoded_on_gpu() -> (Arc<VideoModel>, Arc<FrameFeatures>, Tensor) {
        let model = VideoModel::load_with(&Weights::from_map_unchecked(tiny_weights()), Backend::Gpu)
            .unwrap_or_else(|e| panic!("the model does not load on the GPU: {e}"));
        let pixels =
            Tensor::from_vec(crate::gpu::tests::noise(3 * INPUT_SIZE * INPUT_SIZE, 400), (1, 3, INPUT_SIZE, INPUT_SIZE), &candle_core::Device::Cpu).unwrap();
        let f = model.frame_features(&pixels).unwrap();
        assert!(f.gpu.is_some(), "the frame is encoded on the GPU");
        (Arc::new(model), Arc::new(f), pixels)
    }

    /// A frame read back from the GPU keeps its GPU copy for the GPU path, so the tracker's budget counts the CPU copy
    /// on top of it.
    #[test]
    fn a_read_back_frame_counts_both_of_its_copies() {
        let Some(turn) = crate::gpu::tests::gpu() else { return };
        if !crate::gpu::tests::tiny_encoder_fits(&turn) {
            return;
        }
        let (model, f, _) = encoded_on_gpu();
        let mut t = VideoTracker::new(model.clone(), Box::new(NoFrames(1))).unwrap();
        t.cache.push_back((0, f.clone()));
        let on_gpu = t.state_bytes();
        assert!(on_gpu > 0, "the GPU copy counts");
        assert!(model.try_gpu_encode::<()>(|_| Err(Error::Budget("test device buffer limit".into()))).is_none());
        assert!(model.try_gpu_encode(|_| Ok(())).is_none(), "later encoder calls must skip the same device limit");
        assert!(model.gpu_on().is_some(), "other GPU work remains available");
        model.cpu_features(&f, || Err(Error::Input("no frame".into()))).unwrap();
        assert_eq!(t.state_bytes(), on_gpu + FEATURE_BYTES, "the CPU copy counts as well");
        model.disable_gpu();
        t.release_disabled_gpu_copies();
        assert_eq!(t.state_bytes(), FEATURE_BYTES, "the cached CPU copy survives after the GPU copy is released");
    }

    /// A failed GPU can neither return its features nor count on the source giving the frame back.
    #[test]
    fn gpu_failure_reuses_input_and_keeps_cpu_features_for_the_next_object() {
        let Some(turn) = crate::gpu::tests::gpu() else { return };
        if !crate::gpu::tests::tiny_encoder_fits(&turn) {
            return;
        }
        let (model, f, pixels) = encoded_on_gpu();
        let bad = Tensor::zeros((1, 3, 32, 32), DType::F32, &candle_core::Device::Cpu).unwrap();
        assert!(matches!(model.frame_features(&bad), Err(Error::Input(_))) && model.gpu_on().is_some(), "invalid sizes leave the GPU enabled");
        let mut tracker = VideoTracker::new(model.clone(), Box::new(NoFrames(1))).unwrap();
        tracker.cache_features(0, f.clone());
        model.disable_gpu();
        tracker.release_disabled_gpu_copies();
        let encoded_again = std::cell::Cell::new(false);
        let r = model.cpu_features(&f, || {
            encoded_again.set(true);
            Err(Error::Input("no frame".into()))
        });
        assert!(r.is_err() && encoded_again.get(), "the CPU path asked for the frame's pixels");
        assert!(f.cpu.get().is_none(), "nothing was read back");
        tracker.cpu_features(0, f, Some(pixels)).unwrap();
        let (cached, pixels) = tracker.features(0).unwrap();
        assert!(pixels.is_none() && cached.gpu.is_none() && cached.cpu.get().is_some(), "the next object reuses the CPU features");
    }

    /// The GPU path of a tracked frame, a mask prompt and a click (the memory bank, the no-memory embedding, the
    /// decoder's prompts, the mask for the memory with its threshold or sigmoid and scale, the memory encoder) gives
    /// what the CPU path gives, on random weights, for an object that is there and for one that is not.
    #[test]
    fn the_gpu_path_tracks_as_the_cpu_path() {
        let Some(turn) = crate::gpu::tests::gpu() else { return };
        // the memory attention of a 2-frame bank scores 4096 tokens against 8192 memory rows and the pointers
        if !crate::gpu::tests::tiny_encoder_fits(&turn) || !crate::gpu::tests::attention_scores_fit(&turn, 2 * GRID * GRID + 64) {
            return;
        }
        let mut map = tiny_weights();
        // weights where each piece shows: the IoU head prefers the last of the three masks, and the no-memory and temporal
        // embeddings are large enough to move the result
        let cpu = &candle_core::Device::Cpu;
        let scaled = |n: usize, seed: u32, k: f32| crate::gpu::tests::noise(n, seed).iter().map(|v| v * k).collect::<Vec<f32>>();
        map.insert("mask_decoder.iou_prediction_head.proj_out.bias".into(), Tensor::new(&[0f32, -5.0, -5.0, 5.0], cpu).unwrap());
        map.insert("no_memory_embedding".into(), Tensor::from_vec(scaled(256, 301, 5.0), (1, 1, 256), cpu).unwrap());
        map.insert("memory_temporal_positional_encoding".into(), Tensor::from_vec(scaled(7 * 64, 302, 20.0), (7, 1, 1, 64), cpu).unwrap());
        for (score, frames, what) in [(100.0f32, 3, "present"), (-100.0, 2, "absent")] {
            let mut map = map.clone();
            map.insert("mask_decoder.pred_obj_score_head.proj_out.bias".into(), Tensor::new(&[score], &candle_core::Device::Cpu).unwrap());
            let clips = gpu_and_cpu_clip(&Weights::from_map_unchecked(map), frames, score > 0.0);
            assert!(clips[0].0.iter().filter(|m| matches!(m.object, ObjectId(1) | ObjectId(2))).all(|m| m.occluded == (score < 0.0)), "{what}");
            compare_clips(&clips, what);
        }
    }

    /// The memory bank of `frame` for an object prompted on the `cond` frames and tracked on the `tracked` ones: the
    /// clip frame and distance of each memory frame, and the number of object pointers.
    fn bank_of(t: &VideoTracker<'_>, cond: &[usize], tracked: &[usize], frame: usize, reverse: bool) -> (Vec<(usize, usize)>, usize) {
        let cpu = &candle_core::Device::Cpu;
        // the kept result says which clip frame it is
        let out = |f: usize| FrameOut {
            memory: Memory { features: Tensor::zeros((1, 64), DType::F32, cpu).unwrap(), pos: t.model.memory_encoder.position().clone() },
            gpu_memory: None,
            pointer: Tensor::zeros((1, 256), DType::F32, cpu).unwrap(),
            result: Some(FrameMask { frame: f, object: ObjectId(1), logits: vec![], iou: 0.0, object_score: 0.0, occluded: false }),
        };
        let keep = |frames: &[usize]| frames.iter().map(|f| (*f, out(*f))).collect();
        let obj = ObjectState { cond: keep(cond), non_cond: keep(tracked) };
        let (frames, pointers) = t.bank_parts(&obj, frame, reverse).unwrap();
        let frames = frames.iter().map(|(o, off)| (o.result.as_ref().unwrap().frame, *off)).collect();
        (frames, pointers.map_or(0, |(tokens, _)| tokens.dim(0).unwrap() / 4))
    }

    /// A clip corrected on many frames: what a tracked frame attends to stops growing with the corrections (with all of
    /// them the score buffer outgrew the GPU and every frame ran on the CPU), and keeps the prompts around the frame.
    #[test]
    fn the_memory_bank_does_not_grow_with_the_number_of_prompted_frames() {
        let model = VideoModel::load_with(&Weights::from_map_unchecked(tiny_weights()), Backend::Cpu).unwrap();
        let t = VideoTracker::new(Arc::new(model), Box::new(NoFrames(1000))).unwrap();
        let conditioning = |bank: &[(usize, usize)]| bank.iter().filter(|(_, off)| *off == 0).map(|(f, _)| *f).collect::<Vec<_>>();
        for reverse in [false, true] {
            let sizes = [40, 200].map(|n| {
                let cond: Vec<usize> = (0..n).map(|i| i * 5).collect();
                let tracked: Vec<usize> = (0..n * 5).filter(|f| f % 5 != 0).collect();
                let (bank, pointers) = bank_of(&t, &cond, &tracked, 102, reverse);
                let chosen = conditioning(&bank);
                assert!(chosen.contains(&100) && chosen.contains(&105), "the prompts on both sides: {chosen:?}");
                (bank.len(), pointers)
            });
            assert_eq!(sizes[0], sizes[1], "reverse {reverse}: memory frames and pointers of 40 and 200 prompts");
        }
        // the only prompt on one side is kept although many on the other side are closer
        let lopsided: Vec<usize> = (0..30).chain([500]).collect();
        let (bank, _) = bank_of(&t, &lopsided, &[], 40, false);
        assert!(conditioning(&bank).contains(&500) && conditioning(&bank).contains(&29), "{bank:?}");
        // a few prompts are all attended to, however far away
        let few = [0, 300, 600, 999];
        assert_eq!(conditioning(&bank_of(&t, &few, &[], 10, false).0), few);
        // prompted on every frame, the frames just before are still seen, each once
        let every: Vec<usize> = (0..200).collect();
        let (bank, _) = bank_of(&t, &every, &[], 100, false);
        let mut seen: Vec<usize> = bank.iter().map(|(f, _)| *f).collect();
        seen.sort_unstable();
        assert!((100 - (MEMORY_FRAMES - 1)..100).all(|f| seen.contains(&f)), "{bank:?}");
        assert!(seen.windows(2).all(|w| w[0] != w[1]), "a frame is in the bank twice: {bank:?}");
    }

    fn order(starts: &[(u32, usize)], frames: usize, reverse: bool) -> Vec<(u32, usize)> {
        let starts: Vec<(ObjectId, usize)> = starts.iter().map(|(o, s)| (ObjectId(*o), *s)).collect();
        pass_order(&starts, frames, reverse).map(|(o, f)| (o.0, f)).collect()
    }

    /// Forward, every frame is finished for all the objects that have started before the next frame
    /// begins; an object joins the pass at its own start frame.
    #[test]
    fn the_forward_pass_goes_frame_by_frame_over_the_objects_that_have_started() {
        assert_eq!(order(&[(1, 0), (2, 3)], 6, false), [(1, 0), (1, 1), (1, 2), (1, 3), (2, 3), (1, 4), (2, 4), (1, 5), (2, 5)]);
        // Prompts on the same frame go together; the pass starts at the earliest start.
        assert_eq!(order(&[(1, 2), (2, 2)], 4, false), [(1, 2), (2, 2), (1, 3), (2, 3)]);
        assert_eq!(order(&[(1, 2)], 4, false), [(1, 2), (1, 3)]);
    }

    /// Backward, from the last start down to frame 0, leaving out each object's own start frame.
    #[test]
    fn the_backward_pass_goes_frame_by_frame_and_skips_each_objects_own_start() {
        assert_eq!(order(&[(1, 0), (2, 3)], 6, true), [(2, 2), (2, 1), (2, 0)]);
        assert_eq!(order(&[(1, 2), (2, 3)], 6, true), [(2, 2), (1, 1), (2, 1), (1, 0), (2, 0)]);
        assert!(order(&[(1, 0)], 6, true).is_empty(), "nothing before frame 0");
    }

    /// A frame is finished for every object before the next begins, however far apart the prompts
    /// are: the number of frames waiting for an object never grows with the clip.
    #[test]
    fn no_frame_waits_for_an_object_that_has_not_reached_it() {
        let steps = order(&[(1, 0), (2, 1000)], 2000, false);
        let mut waiting = 0usize;
        let mut worst = 0usize;
        let mut seen = std::collections::BTreeMap::<usize, usize>::new();
        for (_, f) in steps {
            let n = seen.entry(f).or_default();
            *n += 1;
            // From frame 1000 on, both objects report each frame back to back.
            if f >= 1000 && *n == 2 {
                waiting -= 1;
            } else if f >= 1000 {
                waiting += 1;
            }
            worst = worst.max(waiting);
        }
        assert!(worst <= 1, "{worst} frames waiting");
    }
}
