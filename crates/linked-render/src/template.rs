//! One full-frame FilmCraft source with an editable EC point-effect stack.
//! Evaluate only the saved stack. The caller owns the source and renders on its device.
//! Source: generated here from scratch with the native EC project and effect builders.
pub use effectcraft_gpu::BufferEffect;
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
use effectcraft_color::Label;
use effectcraft_effects::{find, flatten_params};
use effectcraft_project::{BitDepth, ColorSpace, Comp, GroupKind, ItemId, ItemKind, Layer, LayerSource, Project, PropGroup, Solid, Value, build};
use effectcraft_time::{FrameRate, Tick};
use std::io::Read;
use std::path::Path;

const INVERT: &str = "ec.channel.invert";
const BRIGHT: &str = "ec.color.brightnesscontrast";

pub(super) fn base(width: u32, height: u32, rate: FrameRate, duration: Tick) -> (Project, ItemId) {
    let mut p = Project::default();
    p.settings.bit_depth = BitDepth::Bpc32;
    p.settings.working_space = Some(ColorSpace::Srgb);
    p.settings.linearize = true;
    let mut comp = Comp::new(width, height, rate, duration);
    let solid = Solid { color: [0.0; 3], width, height, pixel_aspect: 1.0 };
    let src = p.add_item("FilmCraft input", Label::Red, None, ItemKind::Solid(solid));
    if let Some(item) = p.item_mut(src) {
        item.linked_input = true;
    }
    let layer = build::layer(&mut p, &comp, "FilmCraft input", LayerSource::Solid { item: src }, (width, height), None);
    comp.layers.push(layer);
    let id = p.add_item("Linked effects", Label::Sandstone, None, ItemKind::Comp(comp.into()));
    (p, id)
}
fn input(p: &mut Project, id: ItemId) -> Result<&mut Layer> {
    p.comp_mut(id).and_then(|c| c.layers.first_mut()).ok_or_else(|| "missing FilmCraft input".into())
}
fn stack(layer: &mut Layer) -> Result<&mut PropGroup> {
    layer.props.sub_mut("effects").ok_or_else(|| "missing effect stack".into())
}

// Before linked_input, the only identity available was the generator's exact
// project settings and item pair. Match both, allowing only the editable stack
// to differ. Never infer a placeholder from a layer or source name alone.
fn template_layer<'a>(p: &Project, id: ItemId, comp: &'a Comp) -> Option<&'a Layer> {
    let layer = comp.layers.first()?;
    let LayerSource::Solid { item } = layer.source else { return None };
    if comp.layers.len() != 1 || layer.name != "FilmCraft input" {
        return None;
    }
    let (mut expected, generated) = base(comp.width, comp.height, comp.frame_rate, comp.duration);
    if id != generated || p.settings != expected.settings {
        return None;
    }
    let source = p.item(item)?;
    expected.item_mut(item)?.linked_input = source.linked_input;
    if expected.item(item)? != source {
        return None;
    }
    stack(input(&mut expected, id).ok()?).ok()?.children.clone_from(&layer.effects()?.children);
    (p.item(id)? == expected.item(id)?).then_some(layer)
}

pub(super) fn contains_input(p: &Project, id: ItemId, comp: &Comp) -> bool {
    comp.layers.iter().any(|layer| matches!(layer.source, LayerSource::Solid { item } if p.item(item).is_some_and(|s| s.linked_input)))
        || template_layer(p, id, comp).is_some()
}

/// Validated input template. Only the two supported point operations are evaluated.
pub struct Scene {
    extent: [u32; 2],
    layer: Layer,
}
impl Scene {
    /// Load the saved template without executing scripts or opening media.
    pub fn open(path: &Path) -> Result<Self> {
        Self::open_with_bytes(path).map(|(scene, _)| scene)
    }

    /// Return the exact bytes parsed by this worker so the export host can
    /// check the committed snapshot without a second file read.
    pub fn open_with_bytes(path: &Path) -> Result<(Self, Vec<u8>)> {
        const MAX: u64 = 4 * 1024 * 1024;
        let file = std::fs::File::open(path)?;
        if !file.metadata()?.is_file() {
            return Err("expected a regular EC project file".into());
        }
        let mut s = String::new();
        file.take(MAX + 1).read_to_string(&mut s)?;
        if s.len() as u64 > MAX {
            return Err("EC link project exceeds 4 MiB".into());
        }
        Ok((Self::parse(&s)?, s.into_bytes()))
    }

    fn parse(s: &str) -> Result<Self> {
        let (p, notes) = Project::from_json_repaired(s)?;
        if !notes.is_empty() {
            return Err("EC project needed repairs".into());
        }
        // Permit edits to the stack only. Reject any other render change instead of
        // silently ignoring layers, masks, transforms or project colour settings.
        let (&id, comp) = p.comps().next().ok_or("missing linked composition")?;
        let extent = [comp.width, comp.height];
        if comp.duration <= Tick::ZERO || comp.frame_rate.num <= 0 || comp.frame_rate.den <= 0 {
            return Err("invalid linked composition time base".into());
        }
        let layer = template_layer(&p, id, comp).filter(|_| p.items.len() == 2).ok_or("only edits to the FilmCraft input effect stack are supported")?;
        let effects = layer.effects().ok_or("missing effects")?;
        if effects.children.len() > 12 {
            return Err("at most 12 point effects supported".into());
        }
        for node in &effects.children {
            let group = node.as_group().ok_or("expected an effect group")?;
            let GroupKind::Effect { effect } = &group.kind else {
                return Err("expected EC effect".into());
            };
            if !matches!(effect.as_str(), INVERT | BRIGHT) || effect != &group.match_id {
                return Err(format!("unsupported EC effect {effect}").into());
            }
            let spec = find(effect).ok_or("unknown effect")?;
            if group.children.len() != spec.params.len() {
                return Err("unexpected effect properties".into());
            }
            for param in &spec.params {
                let prop = group.get(param.id).ok_or("missing parameter")?;
                if prop.has_expression() || prop.keys.windows(2).any(|k| k[0].time >= k[1].time) {
                    return Err("expressions or unsorted keys unsupported".into());
                }
                for v in std::iter::once(&prop.value).chain(prop.keys.iter().map(|k| &k.value)) {
                    match (param.id, v) {
                        ("channel", Value::Enum(0)) | ("useLegacy", Value::Bool(_)) | ("brightness" | "contrast" | "blend", Value::Scalar(_)) => {}
                        _ => return Err(format!("unsupported EC parameter {}", param.id).into()),
                    }
                }
            }
        }
        Ok(Self { layer: layer.clone(), extent })
    }
    /// Canvas size in pixels.
    pub fn extent(&self) -> [u32; 2] {
        self.extent
    }

    /// Evaluate only the settings at the requested composition tick.
    pub fn at(&self, t: Tick) -> Result<Vec<BufferEffect>> {
        if !self.layer.is_active_at(t) {
            return Err("outside EC input duration".into());
        }
        let local = self.layer.layer_time(t);
        let mut result = Vec::new();
        for group in self.layer.effects().ok_or("missing effects")?.groups().filter(|g| g.enabled) {
            let params = flatten_params(group, &mut |prop| prop.value_at(local));
            let setting = match group.match_id.as_str() {
                INVERT if params.e("channel") == 0 => BufferEffect::InvertRgb { mix: 1. - params.f("blend") as f32 / 100. },
                BRIGHT => BufferEffect::BrightnessContrast {
                    brightness: params.f("brightness") as f32,
                    contrast: params.f("contrast") as f32,
                    legacy: params.b("useLegacy"),
                },
                _ => return Err("unsupported effect or channel".into()),
            };
            if !setting.is_valid() {
                return Err("evaluated EC effect settings exceed the linked renderer's range".into());
            }
            result.push(setting);
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reject_invalid_settings_only_at_the_evaluated_tick() -> Result<()> {
        use effectcraft_project::Keyframe;
        for (effect, param, good, invalid) in [(INVERT, "blend", 100., 125.), (BRIGHT, "brightness", 150., 151.), (BRIGHT, "contrast", -100., -101.)] {
            let (mut project, id) = base(320, 180, FrameRate::FPS_30, Tick::from_seconds_f64(2.));
            let mut group =
                effectcraft_effects::instantiate(find(effect).ok_or("missing effect")?, &mut build::Ids(&mut project.next_id), effect, [320., 180.]);
            let next = FrameRate::FPS_30.frame_duration();
            group.prop_mut(param).ok_or("missing parameter")?.keys =
                vec![Keyframe::new(Tick::ZERO, Value::Scalar(good)), Keyframe::new(next, Value::Scalar(invalid))];
            stack(input(&mut project, id)?)?.children.push(group.into());
            let scene = Scene::parse(&project.to_json())?;
            assert!(!scene.at(Tick::ZERO)?.is_empty());
            assert!(scene.at(next).is_err(), "{param}");
        }
        Ok(())
    }

    #[test]
    fn placeholder_never_becomes_a_solid_after_an_unsupported_edit() -> Result<()> {
        let (mut project, id) = base(320, 180, FrameRate::FPS_30, Tick::from_seconds_f64(2.));
        assert!(Scene::parse(&project.to_json())?.at(Tick::ZERO)?.is_empty());
        let layer = input(&mut project, id)?;
        layer.props.prop_mut("transform/opacity").ok_or("missing opacity")?.value = Value::Scalar(40.);
        layer.name = "Background".into();
        assert!(Scene::parse(&project.to_json()).is_err());
        for item in project.items.values_mut() {
            item.name = "Artwork".into();
        }
        // Saved artwork must be rendered by the in-process host. The template
        // evaluator must never substitute an identity stack for its pixels.
        assert!(Scene::parse(&project.to_json()).is_err());
        input(&mut project, id)?.switches.adjustment = true;
        assert!(Scene::parse(&project.to_json()).is_err());
        Ok(())
    }
}
