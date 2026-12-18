use super::frames::frame_blend_mode;
use super::{
    Arc, Buf, EffectHost, EvalCtx, FrameBlend, Image, ItemKind, Layer, LayerPixels, LayerSource, Mat3, ParallelIterator, Params, Renderer, Tick, three_d, vec2,
};
use effectcraft_effects::{BufGrid, Footprint};
use effectcraft_geom::Vec2;
use rayon::prelude::{IndexedParallelIterator, ParallelSliceMut};

/// Layer parameters and audio for effects (see [`effectcraft_effects::EffectHost`]). What it
/// hands out is in effect space (see [`effect_bounds`]): the other layer's for its pixels, the
/// running layer's for its own frames and the comp scene.
pub(crate) struct FxHost<'r, 'a, 'c> {
    pub(crate) r: &'r Renderer<'a>,
    pub(crate) ctx: &'c EvalCtx<'a>,
    pub(crate) layer: &'c Layer,
    /// Where the stack's effect space starts in layer coordinates (zero on adjustment layers,
    /// whose effects run on the comp below).
    pub(crate) origin: [f64; 2],
    /// The stack runs on the comp below (an adjustment layer composited), not on the layer's
    /// own source (any layer's content, an adjustment layer's too when another effect reads it).
    pub(crate) adjustment: bool,
    /// Index of the effect being rendered (bounds `self_at` to effects before it).
    pub(crate) index: usize,
    pub(crate) original: Option<&'c Buf>,
}

impl FxHost<'_, '_, '_> {
    /// Another layer's pixels for a layer parameter, in its effect space; `layer_space`: `buf`
    /// is still in layer space (its source or its content).
    fn pixels(&self, other: &Layer, mut buf: Buf, layer_space: bool) -> LayerPixels {
        let (size, origin) = if layer_space { self.ctx.source_effect_bounds(other) } else { self.ctx.effect_bounds(other) };
        if layer_space {
            buf.rebase(origin);
        }
        LayerPixels { buf, size, footprint: None }
    }
}

/// The grid a Comp-space read ([`EffectHost::to_comp_space`]) is resampled onto: the effect's
/// `input` grown by whole pixels to cover the stack's rectangle too (`extent` pixels from the
/// effect-space origin), so the read lines up pixel for pixel with the buffer it is fitted to
/// and reaches what earlier effects added around the layer. With no input known, the rectangle
/// at `scale` (the read's own). The input's grid is used as it is, a buffer the renderer already
/// holds; a larger one is held to a solid's pixel count by lowering its scale
/// ([`capped_size`]: whoever reads it resamples by its scale). `None` when it has no finite size.
pub(crate) fn comp_space_grid(extent: [f64; 2], input: Option<BufGrid>, scale: f64) -> Option<BufGrid> {
    let g = input.unwrap_or(BufGrid { width: 0, height: 0, offset: [0.0; 2], scale });
    // In the input's pixels: it spans 0..its size, the rectangle `offset..offset + extent·scale`.
    let span = |offset: f64, extent: f64, n: u32| (offset.floor().min(0.0), (offset + extent * g.scale).ceil().max(f64::from(n)));
    let ((x0, x1), (y0, y1)) = (span(g.offset[0], extent[0], g.width), span(g.offset[1], extent[1], g.height));
    let (w, h) = (x1 - x0, y1 - y0);
    if !(g.scale.is_finite() && g.scale > 0.0 && w.is_finite() && h.is_finite() && w >= 1.0 && h >= 1.0) {
        return None;
    }
    if (w, h) == (f64::from(g.width), f64::from(g.height)) {
        return Some(g);
    }
    let (k, width, height) = super::pipeline::capped_size(w, h, 1.0);
    Some(BufGrid { width, height, offset: [(g.offset[0] - x0) * k, (g.offset[1] - y0) * k], scale: g.scale * k })
}

/// Comp point `c` in the effect space of the layer `from_comp` maps the comp into. With `depth`
/// (that layer's camera depth, see [`EffectHost::to_comp_space`]), `None` where the camera does not
/// see it: behind the eye or nearer than the near plane, as `three_d::compose` cuts it.
fn seen_at(from_comp: &Mat3, c: Vec2, depth: Option<[f64; 3]>) -> Option<Vec2> {
    let Some(d) = depth else { return Some(from_comp.apply(c)) };
    let m = &from_comp.0;
    let w = m[2][0] * c.x + m[2][1] * c.y + m[2][2];
    if w <= 0.0 {
        return None;
    }
    let q = vec2((m[0][0] * c.x + m[0][1] * c.y + m[0][2]) / w, (m[1][0] * c.x + m[1][1] * c.y + m[1][2]) / w);
    (d[0] * q.x + d[1] * q.y + d[2] >= three_d::camera::NEAR).then_some(q)
}

/// The comp's camera and first light relative to `layer`, in its layer pixels (see
/// [`EffectHost::comp_scene`]): the comp camera's view of the layer (as if 3D at its transform),
/// brought back into the layer's own pixel grid through the inverse of how the layer itself
/// composites.
pub(crate) fn comp_scene(ctx: &EvalCtx, layer: &Layer) -> Option<effectcraft_effects::CompScene> {
    let world = if ctx.effects_in_comp(layer) { effectcraft_geom::Mat4::IDENTITY } else { ctx.world_matrix(layer) };
    let (cam, _, _) = ctx.camera();
    let p = (cam * world).0;
    let back = if ctx.effects_in_comp(layer) { effectcraft_geom::Mat3::IDENTITY } else { ctx.layer_to_comp(layer).0.inverse()? }.0;
    let rows = [p[0], p[1], p[3]];
    let camera: [[f64; 4]; 3] = std::array::from_fn(|i| std::array::from_fn(|j| (0..3).map(|k| back[i][k] * rows[k][j]).sum()));
    let inv = world.inverse();
    let light = three_d::light::lights_at(ctx).first().and_then(|l| {
        let inv = inv.as_ref()?;
        let pos = inv.apply(l.pos);
        let dir = inv.apply_vec(l.dir);
        let len = (dir.x * dir.x + dir.y * dir.y + dir.z * dir.z).sqrt().max(1e-12);
        let kind = match l.kind {
            effectcraft_project::LightKind::Parallel => 0,
            effectcraft_project::LightKind::Ambient => 2,
            _ => 1,
        };
        Some(effectcraft_effects::CompLight { pos: [pos.x, pos.y, pos.z], dir: [dir.x / len, dir.y / len, dir.z / len], color: l.color, kind })
    });
    let camera_layer = ctx.comp.active_camera(ctx.time).is_some();
    Some(effectcraft_effects::CompScene { camera: Some(camera), camera_layer, light })
}

/// Nesting limit for effects that render layers (other layers, other times).
pub(crate) const MAX_FX_DEPTH: usize = 8;

impl EffectHost for FxHost<'_, '_, '_> {
    fn original(&self) -> Option<&Buf> {
        self.original
    }

    fn particles(&self) -> Option<&dyn effectcraft_effects::psim::ParticleSim> {
        self.r.active_accel().and_then(|a| a.particles())
    }
    fn layer(&self, id: u64, masks_and_effects: bool) -> Option<LayerPixels> {
        let other = self.ctx.layer(effectcraft_project::LayerId(id))?;
        if (other.id == self.layer.id && masks_and_effects) || self.r.depth > MAX_FX_DEPTH {
            return None;
        }
        let sub = self.r.nested();
        // A 3D model or primitive layer has no 2D source of its own: an effect referencing one
        // reads it as After Effects does — the layer rendered on its own through the comp's
        // camera (Create 3D Layer Instance's effect), in the layer's effect space (the
        // comp, centred on the layer's anchor).
        if other.source.is_model() {
            let buf = sub.solo_3d(self.ctx, other);
            return Some(self.pixels(other, buf, false));
        }
        // The cached layer buffer is shared; effects get their own copy.
        let buf = if masks_and_effects { (*sub.content_buf(self.ctx, other)?).clone() } else { sub.source(self.ctx, other)? };
        Some(self.pixels(other, buf, !masks_and_effects || !self.ctx.effects_in_comp(other)))
    }

    fn layer_masks(&self, id: u64) -> Option<LayerPixels> {
        let other = self.ctx.layer(effectcraft_project::LayerId(id))?;
        if self.r.depth > MAX_FX_DEPTH {
            return None;
        }
        let sub = self.r.nested();
        if other.source.is_model() {
            return Some(self.pixels(other, sub.solo_3d(self.ctx, other), false));
        }
        let buf = (*sub.layer_input(self.ctx, other, 0)?).clone();
        Some(self.pixels(other, buf, false))
    }

    fn to_comp_space(&self, id: u64, px: LayerPixels, input: Option<BufGrid>) -> LayerPixels {
        let Some(other) = self.ctx.layer(effectcraft_project::LayerId(id)) else { return px };
        // Where each effect space sits in the comp, and the rectangle the stack works on. A
        // stack run on the comp below is already in comp space; its effects still fit a layer
        // parameter to the adjustment layer's own size (`fit_layer`), so the result reports that
        // size to be used as it is.
        let (size, _) = self.ctx.effect_bounds(self.layer);
        let (own_to_comp, extent) = if self.adjustment {
            (Mat3::default(), [self.ctx.comp.width as f64, self.ctx.comp.height as f64])
        } else {
            (self.ctx.layer_to_comp(self.layer).0 * Mat3::translate(vec2(self.origin[0], self.origin[1])), size)
        };
        // A 3D model or primitive is read as the comp's pixels already (`Renderer::solo_3d`).
        let other_to_comp = if other.source.is_model() { Mat3::default() } else { self.ctx.effect_to_comp(other) };
        // Both effect spaces sit in the same place in the comp: the read already lines up.
        if own_to_comp == other_to_comp && px.size == size {
            return px;
        }
        // Nothing finite to resample onto: keep the layer-space read.
        let Some(grid) = comp_space_grid(extent, input, px.buf.scale) else { return px };
        let mut img = Image::new(grid.width, grid.height);
        let mut on = vec![false; grid.width as usize * grid.height as usize];
        // A 3D layer is cut where the comp's camera does not see it, as the 3D compositor cuts it
        // (`three_d::compose`): the camera depth of a point of its effect space, under a
        // perspective camera.
        let depth = (other.is_3d() && !other.source.is_model())
            .then(|| {
                let cam = three_d::active_camera(self.ctx);
                let d = (cam.view * self.ctx.world_matrix(other)).0[2];
                let o = self.ctx.effect_bounds(other).1;
                (!cam.ortho).then_some([d[0], d[1], d[0] * o[0] + d[1] * o[1] + d[3]])
            })
            .flatten();
        // A layer with no extent in the comp (a zero scale) covers none of it: transparent.
        if let Some(from_comp) = other_to_comp.inverse() {
            let (src, area) = (&px.buf, px.size);
            img.rows_mut().zip(on.par_chunks_mut(grid.width.max(1) as usize)).for_each(|((y, row), on)| {
                for (x, (out, on)) in row.iter_mut().zip(on).enumerate() {
                    let c = own_to_comp.apply(vec2((x as f64 + 0.5 - grid.offset[0]) / grid.scale, (y as f64 + 0.5 - grid.offset[1]) / grid.scale));
                    let Some(q) = seen_at(&from_comp, c, depth) else { continue };
                    let (sx, sy) = (q.x * src.scale + src.offset[0], q.y * src.scale + src.offset[1]);
                    if sx.is_finite() && sy.is_finite() {
                        *out = src.img.sample_bilinear(sx, sy);
                        *on = (0.0..area[0]).contains(&q.x) && (0.0..area[1]).contains(&q.y);
                    }
                }
            });
        }
        let footprint = Some(Footprint { grid, on: on.into() });
        LayerPixels { buf: Buf { img, offset: grid.offset, scale: grid.scale }, size, footprint }
    }

    /// The audio of footage layer `id` from `start`, or `None` when the layer is not footage.
    fn audio(&self, id: u64, start: f64, frames: usize, rate: u32) -> Option<Vec<f32>> {
        let other = self.ctx.layer(effectcraft_project::LayerId(id))?;
        let LayerSource::Footage { item } = &other.source else { return None };
        let item = self.ctx.media_item(other, *item);
        let ItemKind::Footage(f) = &self.r.project.item(item)?.kind else { return None };
        if !f.has_audio {
            return None;
        }
        let st = other.layer_time(Tick::from_seconds_f64(start));
        self.r.read(|| self.r.footage.audio(item, f, st, frames, rate))
    }

    fn self_at(&self, layer_time: f64, effects: usize) -> Option<Buf> {
        if self.r.depth > MAX_FX_DEPTH || self.layer.switches.adjustment {
            return None;
        }
        let n = effects.min(self.index);
        let t = self.layer.comp_time(Tick::from_seconds_f64(layer_time));
        let sub = self.r.nested();
        sub.layer_input(&self.ctx.at(t), self.layer, n).map(|b| (*b).clone())
    }

    fn aux(&self) -> Option<Arc<effectcraft_raster::AuxChannels>> {
        self.r.layer_aux(self.ctx, self.layer)
    }

    fn params_at(&self, layer_time: f64) -> Option<Params> {
        let g = self.layer.effects()?.groups().nth(self.index)?;
        let ctx = self.ctx.at(self.layer.comp_time(Tick::from_seconds_f64(layer_time)));
        Some(effectcraft_effects::flatten_params(g, &mut |pr| ctx.value(self.layer, pr)))
    }

    fn param_key_times(&self, id: &str) -> Vec<f64> {
        let Some(p) = effect_param(self.layer, self.index, id) else { return Vec::new() };
        let keys = self
            .ctx
            .property_overrides
            .iter()
            .rev()
            .find(|o| o.layer == self.layer.id && o.prop == p.uid)
            .filter(|o| !o.font)
            .map_or(p.keys.as_slice(), |o| o.keys.as_slice());
        let mut times: Vec<_> = keys.iter().map(|key| key.time.seconds()).collect();
        times.sort_unstable_by(f64::total_cmp);
        times
    }

    fn param_at(&self, effect_index: usize, id: &str, layer_time: f64) -> Option<effectcraft_keyframe::Value> {
        // Only the one property: a simulation samples it at every step. Its keyframes are read
        // at the requested layer time exactly (mapping it to comp time and back rounds under a
        // fractional stretch, so a Hold key there could read its previous value).
        let p = effect_param(self.layer, effect_index, id)?;
        let lt = Tick::from_seconds_f64(layer_time);
        Some(self.ctx.at(self.layer.comp_time(lt)).value_at_layer_time(self.layer, p, lt))
    }

    fn param_is_static(&self, effect_index: usize, id: &str) -> bool {
        let Some(p) = effect_param(self.layer, effect_index, id) else { return false };
        let Some(o) = self.ctx.property_overrides.iter().rev().find(|o| o.layer == self.layer.id && o.prop == p.uid) else {
            return p.keys.is_empty() && !p.has_expression();
        };
        // A whole-value override replaces the target property's keys. A Font override leaves them
        // in place, so those keys still make the value vary over time.
        o.keys.is_empty() && !p.has_expression() && (!o.font || p.keys.is_empty())
    }

    fn comp_scene(&self) -> Option<effectcraft_effects::CompScene> {
        Some(comp_scene(self.ctx, self.layer)?.rebased(self.origin))
    }

    fn layer_at(&self, id: u64, comp_time: f64, masks_and_effects: bool) -> Option<LayerPixels> {
        let other = self.ctx.layer(effectcraft_project::LayerId(id))?;
        if (other.id == self.layer.id && masks_and_effects) || !comp_time.is_finite() || self.r.depth > MAX_FX_DEPTH {
            return None;
        }
        let ctx = self.ctx.at(Tick::from_seconds_f64(comp_time));
        let sub = self.r.nested();
        if other.source.is_model() {
            return Some(self.pixels(other, sub.solo_3d(&ctx, other), false));
        }
        Some(if masks_and_effects {
            self.pixels(other, (*sub.content_buf(&ctx, other)?).clone(), !ctx.effects_in_comp(other))
        } else if other.id == self.layer.id {
            self.pixels(other, sub.source(&ctx, other)?, true)
        } else {
            // Preserve other-layer reads: time effects historically see source + masks.
            self.pixels(other, (*sub.layer_input(&ctx, other, 0)?).clone(), false)
        })
    }

    fn layer_source_at(&self, id: u64, comp_time: f64) -> Option<LayerPixels> {
        let other = self.ctx.layer(effectcraft_project::LayerId(id))?;
        if !comp_time.is_finite() || self.r.depth > MAX_FX_DEPTH {
            return None;
        }
        let ctx = self.ctx.at(Tick::from_seconds_f64(comp_time));
        let sub = self.r.nested();
        if other.source.is_model() {
            return Some(self.pixels(other, sub.solo_3d(&ctx, other), false));
        }
        Some(self.pixels(other, sub.source(&ctx, other)?, true))
    }

    fn comp_time_at_layer(&self, layer_time: f64) -> Option<f64> {
        layer_time.is_finite().then(|| self.layer.comp_time(Tick::from_seconds_f64(layer_time)).seconds())
    }

    fn layer_time_at_comp(&self, comp_time: f64) -> Option<f64> {
        comp_time.is_finite().then(|| self.layer.layer_time(Tick::from_seconds_f64(comp_time)).seconds())
    }

    fn layer_masks_at(&self, id: u64, comp_time: f64) -> Option<LayerPixels> {
        let other = self.ctx.layer(effectcraft_project::LayerId(id))?;
        if !comp_time.is_finite() || self.r.depth > MAX_FX_DEPTH {
            return None;
        }
        let ctx = self.ctx.at(Tick::from_seconds_f64(comp_time));
        let sub = self.r.nested();
        if other.source.is_model() {
            return Some(self.pixels(other, sub.solo_3d(&ctx, other), false));
        }
        // Source and masks without effects, as `layer_masks`: a self-reference can't recurse.
        Some(self.pixels(other, (*sub.layer_input(&ctx, other, 0)?).clone(), false))
    }
}

/// Parameter `id` (a flattened id: match ids joined by `/`) of effect `effect_index` in
/// `layer`'s stack.
fn effect_param<'a>(layer: &'a Layer, effect_index: usize, id: &str) -> Option<&'a effectcraft_project::Property> {
    let mut g = layer.effects()?.groups().nth(effect_index)?;
    let mut path = id.split('/').peekable();
    while let Some(m) = path.next() {
        if path.peek().is_none() {
            return g.children.iter().find_map(|c| match c {
                effectcraft_project::Node::Prop(p) if p.match_id == m => Some(p),
                _ => None,
            });
        }
        g = g.children.iter().find_map(|c| match c {
            effectcraft_project::Node::Group(sg) if sg.match_id == m => Some(sg),
            _ => None,
        })?;
    }
    None
}

/// Whether an instance's keys are in the nested comp's time, so they can go into the comp as they
/// are: not with Time Remap, Responsive Design - Time (a stretched precomp with protected
/// regions), a nested comp that preserves its frame rate (its time is floored to its own frames)
/// or a layer with Frame Blending (it renders the nested comp at two other times and mixes them,
/// so keys would pull the next frame's value in early).
fn keys_in_nested_time(ctx: &EvalCtx, layer: &Layer) -> bool {
    if layer.props.get("timeRemap").is_some() || frame_blend_mode(ctx, layer) != FrameBlend::Off {
        return false;
    }
    let LayerSource::Comp { item } = layer.source else { return true };
    let Some(nc) = ctx.project.comp(item) else { return true };
    let responsive = (layer.stretch - 100.0).abs() > 1e-9 && !super::eval::protected_regions(nc).is_empty();
    !responsive && !nc.preserve_frame_rate
}

/// The Essential Properties overrides of a precomp layer, evaluated at the context time.
pub fn essential_overrides(ctx: &EvalCtx, layer: &Layer) -> Vec<effectcraft_project::essential::Override> {
    use effectcraft_project::essential;
    let over = essential::overridden(layer);
    let Some(g) = essential::group(layer).filter(|_| !over.is_empty()) else { return vec![] };
    let same_time = keys_in_nested_time(ctx, layer);
    let mut out = vec![];
    g.walk("", &mut |_, p| {
        if over.contains(&p.uid)
            && let Some(control) = essential::control_of(&p.match_id)
        {
            // An expression on the instance property replaces its keys. A whole-value override
            // from a collapsed parent replaces the instance's own keys with the parent's; a Font
            // override leaves them in place, so the font merges into their history.
            let parent = ctx.property_overrides.iter().rev().find(|o| o.layer == layer.id && o.prop == p.uid);
            let keys = if !same_time || p.has_expression() {
                vec![]
            } else if let Some(parent) = parent {
                if parent.font {
                    let mut keys = p.keys.clone();
                    for key in &mut keys {
                        effectcraft_project::essential::merge_font(&mut key.value, &parent.value);
                    }
                    keys
                } else {
                    parent.keys.clone()
                }
            } else {
                p.keys.clone()
            };
            out.push(essential::Override { control, value: ctx.value(layer, p), keys });
        }
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Comp, NoFootage, RenderOpts, Renderer};
    use effectcraft_color::Label;
    use effectcraft_project::build::{self, Ids};
    use effectcraft_project::essential::{self, EgControl, EgKind, EgLink, EssentialGraphics};
    use effectcraft_project::{GroupKind, Keyframe, Project, Value};
    use effectcraft_time::FrameRate;

    #[test]
    fn helper_key_times_are_ascending_on_a_reversed_link_target() {
        let second = Tick::from_seconds_f64(1.0);
        let mut project = Project::default();
        let mut comp = Comp::new(16, 16, FrameRate::FPS_30, second + second);
        let mut source = build::layer(&mut project, &comp, "Source", LayerSource::Null, (16, 16), None);
        let mut reversed = build::layer(&mut project, &comp, "Reversed", LayerSource::Null, (16, 16), None);
        reversed.start_time = second;
        reversed.stretch = -100.0;
        let opacity = source.props.prop_mut("transform/opacity").unwrap();
        opacity.keys = vec![Keyframe::new(Tick::ZERO, Value::Scalar(10.0)), Keyframe::new(Tick::from_seconds_f64(0.75), Value::Scalar(20.0))];

        let mut ids = Ids(&mut project.next_id);
        let amount = ids.prop("amount", "Amount", Value::Scalar(0.0));
        let target = EgLink { layer: reversed.id, prop: amount.uid };
        let mut effect = ids.group("helper", "Helper").with(amount);
        effect.kind = GroupKind::Effect { effect: "org.test.helper".into() };
        reversed.props.sub_mut("effects").unwrap().children.push(effect.into());
        comp.essential = Some(EssentialGraphics {
            name: "Template".into(),
            controls: vec![EgControl {
                id: 1,
                name: "Amount".into(),
                kind: EgKind::Property { layer: source.id, prop: opacity.uid, links: vec![target] },
                as_type: None,
            }],
        });
        comp.layers.extend([source, reversed]);
        let cid = project.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(comp.into()));
        essential::sync_project(&project.clone(), &mut project);

        let comp = project.comp(cid).unwrap();
        let layer = comp.layer(target.layer).unwrap();
        let ctx = EvalCtx::new(&project, cid, comp, Tick::ZERO);
        let renderer = Renderer::new(&project, &NoFootage, RenderOpts::default());
        let host = FxHost { r: &renderer, ctx: &ctx, layer, origin: [0.0; 2], index: 0, original: None };
        assert_eq!(host.param_key_times("amount"), [0.25, 1.0]);
        assert!(host.param_key_times("missing").is_empty());
    }
}
