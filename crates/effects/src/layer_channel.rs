//! Footage channel groups read through a layer parameter: a plug-in effect's channel
//! parameter names an OpenEXR layer (`albedo`, `normals`, ...) of the footage that the layer
//! chosen in one of its layer parameters shows, and reads it as a picture
//! ([`layer_channel_image`]).
//!
//! What such an effect reads is declared before the frame renders ([`declare_channel_params`],
//! [`channel_reads`]), so the footage source decodes only those channels, as the 3D Channel
//! effects declare theirs ([`crate::aux_needs`]).

use std::collections::HashMap;
use std::sync::{PoisonError, RwLock};

use crate::util::gen_image;
use crate::{Buf, EffectCtx, Image, LayerChannel, LayerPixels, Params};
use effectcraft_raster::Px;
use effectcraft_raster::channels3d::LayerPlanes;

/// Per effect id: its channel parameters as (channel parameter id, layer parameter id).
static DECLARED: RwLock<Option<HashMap<String, Vec<(String, String)>>>> = RwLock::new(None);

/// Say that effect `effect`'s parameters `pairs` (channel parameter id, the id of the layer
/// parameter whose footage it reads) each hold the name of an OpenEXR layer to read, replacing
/// what was said for `effect` before (an empty list forgets it). A plug-in effect's manifest
/// says this when it is registered.
pub fn declare_channel_params(effect: &str, pairs: Vec<(String, String)>) {
    let mut d = DECLARED.write().unwrap_or_else(PoisonError::into_inner);
    let map = d.get_or_insert_with(HashMap::new);
    if pairs.is_empty() {
        map.remove(effect);
    } else {
        map.insert(effect.to_string(), pairs);
    }
}

/// Whether any effect has channel parameters ([`declare_channel_params`]): without one, walking
/// a project for [`channel_reads`] finds nothing.
pub fn any_declared() -> bool {
    DECLARED.read().unwrap_or_else(PoisonError::into_inner).as_ref().is_some_and(|m| !m.is_empty())
}

/// Whether effect `effect` has channel parameters ([`declare_channel_params`]): only then can
/// [`channel_reads`] find anything, so callers can skip evaluating its parameters.
pub fn declares_channels(effect: &str) -> bool {
    DECLARED.read().unwrap_or_else(PoisonError::into_inner).as_ref().is_some_and(|m| m.contains_key(effect))
}

/// Whether parameter `param` of effect `effect` is one of its channel parameters
/// ([`declare_channel_params`]): like the 3D Channel effects' channel pickers it can't be
/// animated, since what a frame reads is declared from its value before it renders.
pub fn is_channel_param(effect: &str, param: &str) -> bool {
    DECLARED.read().unwrap_or_else(PoisonError::into_inner).as_ref().and_then(|m| m.get(effect)).is_some_and(|pairs| pairs.iter().any(|(c, _)| c == param))
}

/// What effect `effect` with parameter values `params`, applied to layer `own`, reads through its
/// channel parameters ([`declare_channel_params`]): (layer id, OpenEXR layer name) pairs, once
/// each. A channel parameter whose layer parameter has no layer reads the footage of the
/// effect's own layer ([`read_layer`]); one without a name reads nothing.
pub fn channel_reads(effect: &str, params: &Params, own: Option<u64>) -> Vec<(u64, String)> {
    let d = DECLARED.read().unwrap_or_else(PoisonError::into_inner);
    let Some(pairs) = d.as_ref().and_then(|m| m.get(effect)) else { return vec![] };
    let mut out: Vec<(u64, String)> = vec![];
    for (channel, layer) in pairs {
        // (as the render reads it: surrounding spaces are no part of the name)
        let group = params.s(channel).trim();
        let Some(lid) = read_layer(params, layer, own) else { continue };
        if group.is_empty() || out.iter().any(|(l, g)| *l == lid && g == group) {
            continue;
        }
        out.push((lid, group.to_string()));
    }
    out
}

/// The layer a channel parameter reads the footage of: the layer chosen in its layer parameter
/// `layer_param`, else (none chosen) `own`, the layer the effect is applied to.
pub fn read_layer(params: &Params, layer_param: &str, own: Option<u64>) -> Option<u64> {
    params.get(layer_param).and_then(|v| v.as_layer()).or(own)
}

/// OpenEXR layer `group` of the footage the layer chosen in layer parameter `layer_param`
/// (the effect's own layer when none is chosen, [`read_layer`])
/// shows at **layer time** `layer_time` (seconds, of the effect's own layer), resampled into
/// `grid`'s pixels (its size, offset and scale; its pixels are not read) as a layer parameter's
/// layer is ([`crate::util::fit_layer`], centred): the source frame that layer's own picture
/// shows then, with none of its masks and effects, its channels mapped into RGBA as
/// [`crate::AuxChannels::layer_image`] says, values as stored. Box filtered where the grid is
/// coarser than the channels, so a reduced preview reads local averages. The comp time is found
/// as a plug-in's layer input finds it. `None` when that layer (chosen or the effect's own) is
/// not footage, its footage has no such layer, or there is no frame. Only the grid's pixels are made: the planes
/// are sampled where they land, not first turned into a picture of their own size.
pub fn layer_channel_image(ctx: &EffectCtx, grid: &Buf, layer_param: &str, group: &str, layer_time: f64) -> Option<Image> {
    let host = ctx.env.host?;
    let lid = read_layer(ctx.params, layer_param, host.own_layer())?;
    let other = host.layer_channel_at(lid, ctx.env.comp_time + (layer_time - ctx.time), group)?;
    fit_channel_area(ctx, grid, &other)
}

/// [`fit_layer_area`] of the picture `other`'s planes make, read from the planes directly.
/// `None` when its footage has no such layer.
pub fn fit_channel_area(ctx: &EffectCtx, b: &Buf, other: &LayerChannel) -> Option<Image> {
    let planes = other.aux.layer_planes(&other.group)?;
    Some(fit_area(ctx, b, &planes, other.offset, other.scale, other.size))
}

/// [`crate::util::fit_layer`] (centred, not stretched) with a box filter where `b`'s pixels
/// cover more than one of `other`'s: each pixel is the area-weighted average of the pixels it
/// covers (outside `other` counts as transparent), else a bilinear sample.
pub fn fit_layer_area(ctx: &EffectCtx, b: &Buf, other: &LayerPixels) -> Image {
    fit_area(ctx, b, &other.buf.img, other.buf.offset, other.buf.scale, other.size)
}

/// Pixels to resample: a picture, or a channel group's planes read as one.
trait Source: Sync {
    fn width(&self) -> u32;
    fn height(&self) -> u32;
    /// The pixel at (`x`, `y`), transparent black outside.
    fn get(&self, x: i64, y: i64) -> Px;
    /// A bilinear sample, transparent outside ([`Image::sample_bilinear`]).
    fn bilinear(&self, x: f64, y: f64) -> Px;
}

impl Source for Image {
    fn width(&self) -> u32 {
        self.width
    }
    fn height(&self) -> u32 {
        self.height
    }
    fn get(&self, x: i64, y: i64) -> Px {
        Image::get(self, x, y)
    }
    fn bilinear(&self, x: f64, y: f64) -> Px {
        self.sample_bilinear(x, y)
    }
}

impl Source for LayerPlanes<'_> {
    fn width(&self) -> u32 {
        self.width
    }
    fn height(&self) -> u32 {
        self.height
    }
    fn get(&self, x: i64, y: i64) -> Px {
        LayerPlanes::get(self, x, y)
    }
    fn bilinear(&self, x: f64, y: f64) -> Px {
        self.sample_bilinear(x, y)
    }
}

/// [`fit_layer_area`] of `src`, a buffer at `offset` / `scale` (as [`Buf`]'s) of a layer of
/// `size` layer pixels. Row-parallel.
fn fit_area<S: Source>(ctx: &EffectCtx, b: &Buf, src: &S, offset: [f64; 2], scale: f64, size: [f64; 2]) -> Image {
    let (ls, os) = (ctx.layer_size, size);
    let (dx, dy) = ((os[0] - ls[0]) * 0.5, (os[1] - ls[1]) * 0.5);
    let inv = 1.0 / b.scale.max(1e-9);
    let k = scale * inv;
    // A point of the grid (in its pixels) in `other`'s layer pixels, then in its buffer's pixels.
    let at = |x: f64, y: f64| ((x - b.offset[0]) * inv + dx, (y - b.offset[1]) * inv + dy);
    let to_src = |q: (f64, f64)| (q.0 * scale + offset[0], q.1 * scale + offset[1]);
    gen_image(b.img.width, b.img.height, |x, y| {
        let (x, y) = (x as f64, y as f64);
        if k <= 1.0 + 1e-9 {
            let c = to_src(at(x + 0.5, y + 0.5));
            return src.bilinear(c.0, c.1);
        }
        let (x0, y0) = to_src(at(x, y));
        let (x1, y1) = to_src(at(x + 1.0, y + 1.0));
        box_average(src, [x0, y0, x1, y1])
    })
}

/// The area-weighted average of `src` over the rectangle `[x0, y0, x1, y1]` (pixel units,
/// pixel `i` covering `[i, i + 1)`); outside the image counts as transparent black.
fn box_average<S: Source>(src: &S, [x0, y0, x1, y1]: [f64; 4]) -> Px {
    let area = (x1 - x0) * (y1 - y0);
    if !area.is_finite() || area <= 0.0 {
        return [0.0; 4];
    }
    let span = |a: f64, b: f64, n: u32| -> (i64, i64) { ((a.floor().max(0.0)) as i64, (b.ceil().min(n as f64)) as i64) };
    let (cx0, cx1) = span(x0, x1, src.width());
    let (cy0, cy1) = span(y0, y1, src.height());
    let mut sum = [0.0f64; 4];
    for py in cy0..cy1 {
        let wy = (y1.min(py as f64 + 1.0) - y0.max(py as f64)).max(0.0);
        if wy <= 0.0 {
            continue;
        }
        for px in cx0..cx1 {
            let wx = (x1.min(px as f64 + 1.0) - x0.max(px as f64)).max(0.0);
            let p = src.get(px, py);
            for (s, v) in sum.iter_mut().zip(p) {
                *s += v as f64 * wx * wy;
            }
        }
    }
    sum.map(|s| (s / area) as f32)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A guide pass read at a quarter of its resolution is the local average of the pixels each
    /// output pixel covers, not a sample of one of them.
    #[test]
    fn a_coarser_grid_averages_what_each_pixel_covers() {
        let (w, h) = (8u32, 8u32);
        let mut img = Image::new(w, h);
        for y in 0..h {
            for x in 0..w {
                img.set(x, y, [if (x + y) % 2 == 0 { 1.0 } else { 0.0 }, x as f32, 0.0, 1.0]);
            }
        }
        let other = LayerPixels { buf: Buf { img, offset: [0.0; 2], scale: 1.0 }, size: [8.0, 8.0] };
        let params = Params::default();
        let ctx = EffectCtx { params: &params, time: 0.0, layer_size: [8.0, 8.0], seed: 0, adjustment: false, env: Default::default() };
        let grid = Buf { img: Image { width: 2, height: 2, data: vec![] }, offset: [0.0; 2], scale: 0.25 };
        let out = fit_layer_area(&ctx, &grid, &other);
        for p in &out.data {
            assert!((p[0] - 0.5).abs() < 1e-6, "a checkerboard averages to grey, not one of its pixels: {p:?}");
        }
        assert!(out.get(1, 0)[1] > out.get(0, 0)[1], "each pixel averages its own area");
    }

    /// Reading a channel group's planes straight into the grid gives what turning them into a
    /// picture first and resampling that gave, finer and coarser, centred and offset, also where
    /// the grid reaches past the planes (alpha of a group without an alpha channel is 1 inside
    /// and 0 outside).
    #[test]
    fn sampling_the_planes_matches_resampling_their_picture() {
        let (w, h) = (13u32, 9u32);
        let n = (w * h) as usize;
        let ramp = |f: f32| (0..n).map(|i| (i as f32 * f).sin() * 3.0).collect::<Vec<f32>>();
        let aux = std::sync::Arc::new(crate::AuxChannels {
            width: w,
            height: h,
            scale: 0.5,
            channels: vec![("albedo.R".into(), ramp(0.37)), ("albedo.G".into(), ramp(1.1)), ("albedo.B".into(), ramp(-0.23))],
            ..Default::default()
        });
        let Some(img) = aux.layer_image("albedo") else { panic!("the group maps to a picture") };
        let params = Params::default();
        let (mut outside, mut inside) = (false, false);
        for (grid_scale, layer_size, origin) in [(1.0, [20.0, 14.0], [1.5, -2.0]), (0.13, [26.0, 18.0], [0.0; 2]), (0.5, [30.0, 30.0], [3.0, 0.25])] {
            let ctx = EffectCtx { params: &params, time: 0.0, layer_size, seed: 0, adjustment: false, env: Default::default() };
            let (gw, gh) = ((layer_size[0] * grid_scale).ceil() as u32 + 2, (layer_size[1] * grid_scale).ceil() as u32 + 2);
            let grid = Buf { img: Image { width: gw, height: gh, data: vec![] }, offset: [1.0, 1.0], scale: grid_scale };
            let (offset, size) = ([origin[0] * aux.scale, origin[1] * aux.scale], [26.0, 18.0]);
            let pixels = LayerPixels { buf: Buf { img: img.clone(), offset, scale: aux.scale }, size };
            let channel = LayerChannel { aux: aux.clone(), group: "albedo".into(), offset, scale: aux.scale, size };
            let want = fit_layer_area(&ctx, &grid, &pixels);
            let Some(got) = fit_channel_area(&ctx, &grid, &channel) else { panic!("the group is there") };
            assert_eq!(got.data, want.data, "grid scale {grid_scale}");
            outside |= got.data.iter().any(|p| p[3] == 0.0);
            inside |= got.data.iter().any(|p| p[3] > 0.0);
        }
        assert!(outside && inside, "the grids reach past the planes");
    }
}
