//! `UsdPreviewSurface` materials and their textures as metallic-roughness [`Material`]s.
//!
//! USD reads each channel of a material from its own texture, with a scale and a bias; the model
//! keeps colour with opacity in one image and roughness with metalness in another. Images that
//! already hold what the model wants are used as they are; the others are drawn into a new one.
//!
//! One departure from the specification: a texture that cannot be read and names no fallback leaves
//! the surface's own default (grey for the colour), not the black the specification gives it, so
//! that the shape stays visible. The import names the texture.

use std::collections::HashMap;
use std::sync::Arc;

use super::stage::{Input, Prim, Stage};
use super::{Assets, warn};
use crate::{AlphaMode, MAX_IMPORT_TEXTURE_PIXELS, MAX_TEXTURE_PIXELS, Material, Model, TexRef, Texture, Wrap};

/// The grey of a surface that names no colour.
const GREY: f32 = 0.18;

/// How a mesh part uses a material.
#[derive(Clone, Debug)]
pub(super) struct Surface {
    /// Index into the model's materials.
    pub(super) material: usize,
    /// The primvar its textures are placed by.
    pub(super) uv: Option<String>,
    transform: UvTransform,
}

impl Surface {
    /// A texture coordinate of the file (v up) where the renderer looks it up (v down).
    pub(super) fn place_uv(&self, uv: [f64; 2]) -> [f32; 2] {
        let [u, v] = self.transform.apply(uv);
        [u as f32, (1.0 - v) as f32]
    }
}

/// `UsdTransform2d`: scale, then rotate, then move.
#[derive(Clone, Copy, Debug, PartialEq)]
struct UvTransform {
    scale: [f64; 2],
    /// Degrees, counter-clockwise.
    rotation: f64,
    translation: [f64; 2],
}

impl UvTransform {
    const NONE: UvTransform = UvTransform { scale: [1.0; 2], rotation: 0.0, translation: [0.0; 2] };

    fn apply(&self, [u, v]: [f64; 2]) -> [f64; 2] {
        let (sin, cos) = self.rotation.to_radians().sin_cos();
        let (u, v) = (u * self.scale[0], v * self.scale[1]);
        [u * cos - v * sin + self.translation[0], u * sin + v * cos + self.translation[1]]
    }
}

/// A texture as a material reads it.
#[derive(Clone, Debug, PartialEq)]
struct Tex {
    file: String,
    /// The channel a single value comes from.
    channel: usize,
    scale: [f32; 4],
    bias: [f32; 4],
    wrap: [Wrap; 2],
    /// Whether the image is to end in black, which the model has no way to say.
    ends_black: bool,
    /// Whether the stored values are sRGB; `None` until the image is read where the file leaves it
    /// to the image.
    srgb: Option<bool>,
    fallback: Option<[f32; 4]>,
}

impl Tex {
    /// The value of channel `c` where the image holds `stored`.
    fn value(&self, stored: [f32; 4], c: usize, srgb: bool) -> f32 {
        let v = if srgb && c < 3 { to_linear(stored[c]) } else { stored[c] };
        v * self.scale[c] + self.bias[c]
    }

    /// Whether channel `c` of the image is the value itself.
    fn is_plain(&self, c: usize) -> bool {
        self.scale[c] == 1.0 && self.bias[c] == 0.0 && (c == 3 || self.srgb != Some(true))
    }

    /// The single value where the image holds `stored`.
    fn single(&self, stored: [f32; 4]) -> f32 {
        self.value(stored, self.channel, self.srgb == Some(true)).clamp(0.0, 1.0)
    }
}

/// One input of the surface: its value, and the texture it is read from.
#[derive(Clone, Debug, PartialEq)]
struct Channel<const N: usize> {
    value: [f32; N],
    tex: Option<Tex>,
}

/// What a preview surface says.
#[derive(Clone, Debug, PartialEq)]
struct Look {
    base: Channel<3>,
    opacity: Channel<1>,
    roughness: Channel<1>,
    metallic: Channel<1>,
    occlusion: Channel<1>,
    emissive: Channel<3>,
    normal: Option<Tex>,
    threshold: f32,
}

#[derive(Default)]
pub(super) struct Materials {
    /// By what the material is made of (or the plain colour's bits) and whether both sides show.
    known: HashMap<(String, bool), Surface>,
    list: Vec<(Material, Option<Look>)>,
}

impl Materials {
    /// The surface of the material at `path`, or of the plain linear colour `plain` where there
    /// is none.
    pub(super) fn surface(&mut self, stage: &mut Stage, path: Option<&str>, plain: [f32; 4], double_sided: bool) -> Surface {
        let shader = path.and_then(|path| Some((path, preview_surface(stage, path)?)));
        let shader = shader.map(|(path, (material, shader))| (path, format!("{:?} {:?}", material.key(), shader.key()), shader));
        let key = shader.as_ref().map_or_else(|| format!("{:?}", plain.map(f32::to_bits)), |(_, key, _)| key.clone());
        if let Some(known) = self.known.get(&(key.clone(), double_sided)) {
            return known.clone();
        }
        let mut surface = Surface { material: self.list.len(), uv: None, transform: UvTransform::NONE };
        let entry = match shader {
            Some((path, _, shader)) => {
                let mut reader = Reader { stage, surface: &mut surface, placed: false };
                let look = reader.look(&shader);
                let name = path.rsplit('/').next().unwrap_or(path).to_string();
                (Material { name, double_sided, ..look.untextured() }, Some(look))
            }
            None => {
                let alpha_mode = if plain[3] < 1.0 { AlphaMode::Blend } else { AlphaMode::Opaque };
                (Material { name: "Display color".into(), double_sided, alpha_mode, ..Material::plain(plain, 0.0, 0.5) }, None)
            }
        };
        self.list.push(entry);
        self.known.insert((key, double_sided), surface.clone());
        surface
    }

    /// One empty material each, for the meshes to name while they are built.
    pub(super) fn plain(&self) -> Vec<craft_mesh::Material> {
        self.list.iter().map(|(m, _)| craft_mesh::Material::plain(m.name.clone(), m.base_color)).collect()
    }

    /// Give the model its materials, read their textures, and add the tangents normal maps need.
    pub(super) fn finish(self, model: &mut Model, assets: &mut Assets, warnings: &mut Vec<String>) {
        let mut images = Images { assets, warnings, decoded: HashMap::new(), made: HashMap::new(), textures: vec![], pixels_left: MAX_IMPORT_TEXTURE_PIXELS };
        // Where coordinates stay inside the image, how it repeats does not show.
        let mut repeats = vec![false; self.list.len()];
        for p in model.meshes.iter().flat_map(|m| &m.primitives) {
            if let Some(repeats) = p.material.and_then(|m| repeats.get_mut(m)).filter(|r| !**r) {
                *repeats = p.uvs.iter().flatten().any(|v| !(-1e-4..=1.0001).contains(v));
            }
        }
        let list = self.list.into_iter().zip(repeats);
        model.materials = list.map(|((m, look), repeats)| look.map_or(m.clone(), |look| images.textured(m, look, repeats))).collect();
        model.textures = images.textures;
        for p in model.meshes.iter_mut().flat_map(|m| &mut m.primitives) {
            if p.tangents.is_empty() && p.material.and_then(|m| model.materials.get(m)).is_some_and(|m| m.normal_tex.is_some()) {
                p.compute_tangents();
            }
        }
    }
}

/// The material at `path` and its `UsdPreviewSurface` shader.
fn preview_surface(stage: &mut Stage, path: &str) -> Option<(Prim, Prim)> {
    let name = path.rsplit('/').next().unwrap_or(path).to_string();
    let Some(material) = stage.prim_at(path) else {
        warn(&mut stage.warnings, format!("material `{name}` is not in the file"));
        return None;
    };
    if let Input::Node(shader, _) = stage.input(&material, "outputs:surface")
        && stage.text(&shader, "info:id") == Some("UsdPreviewSurface")
    {
        return Some((material, shader));
    }
    warn(&mut stage.warnings, format!("material `{name}` has no preview surface, the only kind that is read; it shows a plain colour"));
    None
}

struct Reader<'s, 'a> {
    stage: &'s mut Stage<'a>,
    surface: &'s mut Surface,
    /// Whether a texture has set the surface's coordinates.
    placed: bool,
}

impl Reader<'_, '_> {
    fn look(&mut self, shader: &Prim) -> Look {
        let specular = self.stage.input_numbers(shader, "inputs:useSpecularWorkflow").and_then(<[f64]>::first).is_some_and(|v| *v != 0.0);
        if specular {
            warn(&mut self.stage.warnings, "specular colours are not read: those materials show as not metallic");
        }
        if self.stage.input_numbers(shader, "inputs:clearcoat").and_then(<[f64]>::first).is_some_and(|v| *v > 0.0) {
            warn(&mut self.stage.warnings, "clear coats were left out");
        }
        if matches!(self.stage.input(shader, "inputs:displacement"), Input::Node(..)) {
            warn(&mut self.stage.warnings, "displacement textures were left out");
        }
        let threshold = self.channel(shader, "inputs:opacityThreshold", [0.0]);
        Look {
            base: self.channel(shader, "inputs:diffuseColor", [GREY; 3]),
            opacity: self.channel(shader, "inputs:opacity", [1.0]),
            roughness: self.channel(shader, "inputs:roughness", [0.5]),
            metallic: if specular { Channel { value: [0.0], tex: None } } else { self.channel(shader, "inputs:metallic", [0.0]) },
            occlusion: self.channel(shader, "inputs:occlusion", [1.0]),
            emissive: self.channel(shader, "inputs:emissiveColor", [0.0; 3]),
            normal: self.channel(shader, "inputs:normal", [0.0, 0.0, 1.0]).tex,
            threshold: threshold.value[0],
        }
    }

    fn channel<const N: usize>(&mut self, shader: &Prim, name: &str, otherwise: [f32; N]) -> Channel<N> {
        match self.stage.input(shader, name) {
            Input::Numbers(v) => {
                let value = v.first_chunk::<N>().map(|v| v.map(|x| x as f32)).filter(|v| v.iter().all(|x| x.is_finite()));
                Channel { value: value.unwrap_or(otherwise), tex: None }
            }
            Input::Node(node, output) if self.stage.text(&node, "info:id") == Some("UsdUVTexture") => {
                let tex = self.texture(&node, &output);
                Channel { value: otherwise, tex }
            }
            Input::Node(..) => {
                warn(&mut self.stage.warnings, "materials computed by other shader nodes than textures show a plain colour there");
                Channel { value: otherwise, tex: None }
            }
            _ => Channel { value: otherwise, tex: None },
        }
    }

    fn texture(&mut self, node: &Prim, output: &str) -> Option<Tex> {
        let file = self.stage.input_text(node, "inputs:file").filter(|f| !f.is_empty())?.to_string();
        self.place(node);
        let four = |v: Option<&[f64]>| v.and_then(<[f64]>::first_chunk::<4>).map(|v| v.map(|x| x as f32)).filter(|v| v.iter().all(|x| x.is_finite()));
        let modes = ["inputs:wrapS", "inputs:wrapT"].map(|name| self.stage.input_text(node, name));
        let wrap = |mode: Option<&str>| match mode {
            Some("clamp" | "black") => Wrap::Clamp,
            Some("mirror") => Wrap::Mirror,
            _ => Wrap::Repeat,
        };
        let srgb = match self.stage.input_text(node, "inputs:sourceColorSpace") {
            Some("sRGB") => Some(true),
            Some("raw") => Some(false),
            _ => None,
        };
        Some(Tex {
            file,
            channel: ["r", "g", "b", "a"].iter().position(|c| *c == output).unwrap_or(0),
            scale: four(self.stage.input_numbers(node, "inputs:scale")).unwrap_or([1.0; 4]),
            bias: four(self.stage.input_numbers(node, "inputs:bias")).unwrap_or([0.0; 4]),
            wrap: modes.map(wrap),
            ends_black: modes.contains(&Some("black")),
            srgb,
            fallback: four(self.stage.input_numbers(node, "inputs:fallback")),
        })
    }

    /// The coordinates a texture is placed by. The model has one set per surface, so the first
    /// texture decides.
    fn place(&mut self, node: &Prim) {
        let mut transform = UvTransform::NONE;
        let mut from = self.stage.input(node, "inputs:st");
        if let Input::Node(t, _) = &from
            && self.stage.text(t, "info:id") == Some("UsdTransform2d")
        {
            let t = t.clone();
            let two = |v: Option<&[f64]>| v.and_then(<[f64]>::first_chunk::<2>).copied().filter(|v| v.iter().all(|x| x.is_finite()));
            transform.scale = two(self.stage.input_numbers(&t, "inputs:scale")).unwrap_or([1.0; 2]);
            transform.translation = two(self.stage.input_numbers(&t, "inputs:translation")).unwrap_or([0.0; 2]);
            transform.rotation = self.stage.input_numbers(&t, "inputs:rotation").and_then(|v| v.first().copied()).filter(|v| v.is_finite()).unwrap_or(0.0);
            from = self.stage.input(&t, "inputs:in");
        }
        let uv = match from {
            Input::Node(reader, _) => self.stage.input_text(&reader, "inputs:varname").map(str::to_string),
            _ => None,
        };
        if !self.placed {
            (self.surface.uv, self.surface.transform, self.placed) = (uv, transform, true);
        } else if self.surface.uv != uv || self.surface.transform != transform {
            warn(&mut self.stage.warnings, "materials that place their textures differently use the placement of the first one");
        }
    }
}

impl Look {
    /// The material before its textures are read.
    fn untextured(&self) -> Material {
        let [r, g, b] = self.base.value;
        let alpha_mode = match (self.threshold > 0.0, self.opacity.tex.is_some() || self.opacity.value[0] < 1.0) {
            (true, true) => AlphaMode::Mask,
            (false, true) => AlphaMode::Blend,
            (_, false) => AlphaMode::Opaque,
        };
        Material {
            base_color: [r, g, b, self.opacity.value[0]],
            metallic: self.metallic.value[0],
            roughness: self.roughness.value[0],
            emissive: self.emissive.value,
            alpha_mode,
            alpha_cutoff: if self.threshold > 0.0 { self.threshold } else { 0.5 },
            ..Material::default()
        }
    }
}

struct Images<'s, 'a> {
    assets: &'s mut Assets<'a>,
    warnings: &'s mut Vec<String>,
    /// The images by file, and whether they are read as sRGB when the material does not say.
    decoded: HashMap<String, Option<(Arc<Texture>, bool)>>,
    /// The model's textures by what they were made from.
    made: HashMap<String, Option<usize>>,
    textures: Vec<Arc<Texture>>,
    pixels_left: u64,
}

impl Images<'_, '_> {
    /// `material` with the textures `look` names. `repeats`: it is used outside of its images.
    fn textured(&mut self, mut material: Material, mut look: Look, repeats: bool) -> Material {
        self.readable(&mut look.base);
        self.readable(&mut look.opacity);
        self.readable(&mut look.roughness);
        self.readable(&mut look.metallic);
        self.readable(&mut look.occlusion);
        self.readable(&mut look.emissive);
        if repeats {
            self.name_repeats(&look);
        }
        let normal = look.normal.take().filter(|t| self.image(&t.file).is_some());
        material = Material { name: material.name, double_sided: material.double_sided, ..look.untextured() };
        let (color, factor) = self.color(&look.base, &look.opacity);
        if color.is_some() {
            material.base_color = [factor[0], factor[1], factor[2], if look.opacity.tex.is_some() { 1.0 } else { look.opacity.value[0] }];
        }
        material.base_color_tex = color;
        let (emissive, factor) = self.color(&look.emissive, &Channel { value: [1.0], tex: None });
        if emissive.is_some() {
            material.emissive = factor;
        }
        material.emissive_tex = emissive;
        self.surface_maps(&mut material, &look);
        material.normal_tex = normal.and_then(|t| self.normal(&t));
        material
    }

    /// Say where textures do not go on outside of their image as the file wants.
    fn name_repeats(&mut self, look: &Look) {
        let (base, opacity, rough, metal) = (&look.base.tex, &look.opacity.tex, &look.roughness.tex, &look.metallic.tex);
        if [base, opacity, rough, metal, &look.occlusion.tex, &look.emissive.tex, &look.normal].into_iter().flatten().any(|t| t.ends_black) {
            warn(self.warnings, "textures that end in black outside their image repeat its edge there instead");
        }
        let differ = |pair: [&Option<Tex>; 2]| matches!(pair, [Some(a), Some(b)] if a.wrap != b.wrap);
        if differ([base, opacity]) || differ([rough, metal]) {
            warn(self.warnings, "textures that are joined into one but repeat differently all repeat as the first one");
        }
    }

    /// The image `file` names.
    fn image(&mut self, file: &str) -> Option<Arc<Texture>> {
        self.read(file).map(|(image, _)| image)
    }

    /// The image `file` names, decoded once, and whether it is sRGB where nothing says: by the
    /// specification, when it has three or four channels of 8 bits.
    fn read(&mut self, file: &str) -> Option<(Arc<Texture>, bool)> {
        if let Some(known) = self.decoded.get(file) {
            return known.clone();
        }
        let image = match self.assets.read(file).map(|bytes| Ok((Texture::decode_within(&bytes, &mut self.pixels_left)?, is_8_bit_color(&bytes)))) {
            Some(Ok((image, srgb))) => Some((Arc::new(image), srgb)),
            Some(Err::<_, crate::ModelError>(e)) => {
                warn(self.warnings, format!("texture `{file}` was left out: {e}"));
                None
            }
            None => {
                warn(self.warnings, format!("texture `{file}` was not found"));
                None
            }
        };
        self.decoded.insert(file.to_string(), image.clone());
        image
    }

    /// Settle how a texture's image is read, or put its fallback in the place of one that cannot be.
    fn readable<const N: usize>(&mut self, channel: &mut Channel<N>) {
        let Some(tex) = &mut channel.tex else { return };
        if let Some((_, srgb)) = self.read(&tex.file) {
            tex.srgb.get_or_insert(srgb);
            return;
        }
        if let Some(fallback) = tex.fallback {
            channel.value = std::array::from_fn(|i| fallback.get(if N == 1 { tex.channel } else { i }).copied().unwrap_or_default());
        }
        channel.tex = None;
    }

    /// The model texture `make` gives for `key`, made once.
    fn once(&mut self, key: String, make: impl FnOnce(&mut Self) -> Option<Arc<Texture>>) -> Option<TexRef> {
        let known = self.made.get(&key).copied();
        let index = known.unwrap_or_else(|| {
            let index = make(self).map(|t| {
                self.textures.push(t);
                self.textures.len() - 1
            });
            self.made.insert(key, index);
            index
        });
        index.map(|texture| TexRef { texture, uv_set: 0 })
    }

    /// `image` repeated as `wrap` says.
    fn wrapped(&mut self, image: &Arc<Texture>, wrap: [Wrap; 2]) -> Option<Arc<Texture>> {
        if image.wrap == wrap {
            return Some(image.clone());
        }
        self.charge(image.width, image.height)?;
        Some(Arc::new(Texture { wrap, ..(**image).clone() }))
    }

    fn charge(&mut self, width: u32, height: u32) -> Option<()> {
        match self.pixels_left.checked_sub(width as u64 * height as u64) {
            Some(left) => {
                self.pixels_left = left;
                Some(())
            }
            None => {
                warn(self.warnings, format!("textures were left out: the model's textures would hold more than {MAX_IMPORT_TEXTURE_PIXELS} pixels"));
                None
            }
        }
    }

    /// An image as large as the largest of `from`, each pixel `at` what they hold there. It repeats
    /// as the first of them does.
    fn draw<const N: usize>(&mut self, from: [Option<&Tex>; N], at: impl Fn([[f32; 4]; N]) -> [f32; 4]) -> Option<Arc<Texture>> {
        let wrap = from.iter().flatten().next()?.wrap;
        let images = from.map(|t| t.and_then(|t| self.image(&t.file)));
        let width = images.iter().flatten().map(|i| i.width).max()?;
        let height = images.iter().flatten().map(|i| i.height).max()?;
        // A wide image and a tall one can each be small enough and their join not.
        if width as u64 * height as u64 > MAX_TEXTURE_PIXELS {
            warn(self.warnings, format!("textures were left out: joined they would be {width}×{height} (at most {MAX_TEXTURE_PIXELS} pixels)"));
            return None;
        }
        self.charge(width, height)?;
        let mut data = Vec::with_capacity(width as usize * height as usize);
        for y in 0..height {
            for x in 0..width {
                data.push(at(std::array::from_fn(|i| images[i].as_ref().map_or([1.0; 4], |image| pixel(image, x, y, width, height)))));
            }
        }
        Some(Arc::new(Texture { width, height, data, wrap }))
    }

    /// The texture of a colour with `opacity` as its alpha, and the factor it is multiplied by.
    fn color(&mut self, color: &Channel<3>, opacity: &Channel<1>) -> (Option<TexRef>, [f32; 3]) {
        let Some(tex) = &color.tex else {
            let alpha =
                opacity.tex.as_ref().and_then(|alpha| self.once(format!("alpha {alpha:?}"), |s| s.draw([Some(alpha)], |[a]| [1.0, 1.0, 1.0, alpha.single(a)])));
            return (alpha, color.value);
        };
        let stored_srgb = tex.srgb != Some(false);
        // A scale can stay outside the image; an offset cannot.
        let factor = [tex.scale[0], tex.scale[1], tex.scale[2]];
        let scaled = tex.bias[..3] == [0.0; 3];
        let made = self.once(format!("color {tex:?} {:?}", opacity.tex), |s| {
            let image = s.image(&tex.file)?;
            let alpha_fits = match &opacity.tex {
                Some(alpha) => alpha.file == tex.file && alpha.wrap == tex.wrap && alpha.channel == 3 && alpha.is_plain(3),
                None => image.data.iter().all(|p| p[3] == 1.0),
            };
            if scaled && stored_srgb && alpha_fits {
                return s.wrapped(&image, tex.wrap);
            }
            s.draw([Some(tex), opacity.tex.as_ref()], |[c, a]| {
                let channel = |i: usize| match (scaled, stored_srgb) {
                    (true, true) => c[i],
                    (true, false) => to_srgb(c[i]),
                    (false, srgb) => to_srgb(tex.value(c, i, srgb)),
                };
                [channel(0), channel(1), channel(2), opacity.tex.as_ref().map_or(1.0, |t| t.single(a))]
            })
        });
        (made, if scaled { factor } else { [1.0; 3] })
    }

    /// Roughness (green) with metalness (blue), and occlusion (red).
    fn surface_maps(&mut self, material: &mut Material, look: &Look) {
        let (rough, metal, occluded) = (look.roughness.tex.as_ref(), look.metallic.tex.as_ref(), look.occlusion.tex.as_ref());
        // The renderer multiplies the image by the number, so a channel without a texture fits only
        // where its number is 0.
        let reads = |t: Option<&Tex>, c: usize, number: f32| t.map_or(number == 0.0, |t| t.channel == c && t.is_plain(c));
        let first = rough.or(metal);
        let one_file = [rough, metal].into_iter().flatten().all(|t| first.is_some_and(|f| f.file == t.file && f.wrap == t.wrap));
        if let Some(tex) = first {
            let as_is = one_file && reads(rough, 1, material.roughness) && reads(metal, 2, material.metallic);
            let key = if as_is { format!("as is {} {:?}", tex.file, tex.wrap) } else { format!("rough {rough:?} metal {metal:?}") };
            material.metallic_roughness_tex = self.once(key, |s| match as_is {
                true => s.image(&tex.file).and_then(|image| s.wrapped(&image, tex.wrap)),
                false => s.draw([rough, metal], |[r, m]| [1.0, rough.map_or(1.0, |t| t.single(r)), metal.map_or(1.0, |t| t.single(m)), 1.0]),
            });
            if material.metallic_roughness_tex.is_some() {
                // The image holds the values; a channel without one keeps its number.
                material.roughness = if rough.is_some() { 1.0 } else { material.roughness };
                material.metallic = if metal.is_some() { 1.0 } else { material.metallic };
            }
        }
        if let Some(tex) = occluded {
            let as_is = reads(occluded, 0, 1.0);
            let key = if as_is { format!("as is {} {:?}", tex.file, tex.wrap) } else { format!("occlusion {tex:?}") };
            material.occlusion_tex = self.once(key, |s| match as_is {
                true => s.image(&tex.file).and_then(|image| s.wrapped(&image, tex.wrap)),
                false => s.draw([Some(tex)], |[o]| [tex.single(o), 1.0, 1.0, 1.0]),
            });
        } else if look.occlusion.value[0] < 1.0 {
            // The model has no number for it, only a texture.
            let value = look.occlusion.value[0].max(0.0);
            material.occlusion_tex = self.once(format!("occlusion {value}"), |s| {
                s.charge(1, 1)?;
                Some(Arc::new(Texture::solid([value, 1.0, 1.0, 1.0])))
            });
        }
    }

    /// A normal map. The renderer reads 0..1 as −1..1, which is what a scale of 2 and a bias of −1
    /// (or neither, in files that leave them out) say; others are drawn that way.
    fn normal(&mut self, tex: &Tex) -> Option<TexRef> {
        let near = |v: [f32; 4], want: f32| v[..3].iter().all(|x| (x - want).abs() < 0.02);
        let usual = (near(tex.scale, 2.0) && near(tex.bias, -1.0)) || (near(tex.scale, 1.0) && near(tex.bias, 0.0));
        let key = if usual { format!("as is {} {:?}", tex.file, tex.wrap) } else { format!("normal {tex:?}") };
        self.once(key, |s| match usual {
            true => s.image(&tex.file).and_then(|image| s.wrapped(&image, tex.wrap)),
            false => s.draw([Some(tex)], |[n]| {
                let axis = |c: usize| (tex.value(n, c, false) * 0.5 + 0.5).clamp(0.0, 1.0);
                [axis(0), axis(1), axis(2), 1.0]
            }),
        })
    }
}

/// What `image` holds at (`x`, `y`) of a `width` × `height` image over the same area.
fn pixel(image: &Texture, x: u32, y: u32, width: u32, height: u32) -> [f32; 4] {
    let scaled = |at: u32, size: u32, of: u32| (at as u64 * size as u64 / of.max(1) as u64) as usize;
    let at = scaled(y, image.height, height) * image.width as usize + scaled(x, image.width, width);
    image.data.get(at).copied().unwrap_or([1.0; 4])
}

/// Whether an image file holds three or four channels of 8 bits.
fn is_8_bit_color(bytes: &[u8]) -> bool {
    let reader = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format().ok();
    let color = reader.and_then(|r| r.into_decoder().ok()).map(|d| image::ImageDecoder::color_type(&d));
    matches!(color, Some(image::ColorType::Rgb8 | image::ColorType::Rgba8))
}

fn to_linear(v: f32) -> f32 {
    if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
}

fn to_srgb(v: f32) -> f32 {
    let v = v.clamp(0.0, 1.0);
    if v <= 0.003_130_8 { v * 12.92 } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 }
}
