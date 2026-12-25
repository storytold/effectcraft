//! Presets that effect helpers read for their own effects. A helper lists the preset file
//! extensions it reads; for such a file it names the effects it holds and their values, and
//! `anim.applyPreset` adds them like a saved preset's effects. Values are set on the parameter
//! with the same id and kind; the rest is reported, not guessed. EffectCraft reads no plug-in's
//! preset format itself: without a helper running, these files are not presets.

use std::sync::OnceLock;

use effectcraft_keyframe::Value as V;
use effectcraft_project::build::Ids;
use effectcraft_project::{Node, PropGroup, Property};

/// Effects with their values by parameter id, the values no parameter took, and a whole
/// EffectCraft preset when the helper answered with one.
pub type Values = (Vec<(String, Vec<(String, V)>)>, Vec<String>, Option<serde_json::Value>);

/// How the host reaches its effect helpers' preset readers.
#[derive(Clone, Copy)]
pub struct PresetReader {
    /// Extensions of the preset files the running helpers read.
    pub extensions: fn() -> Vec<String>,
    /// The running helpers that read presets, with their versions: when these change, every file is
    /// asked about again.
    pub readers: fn() -> Vec<String>,
    /// For each path: (effect id, preset name, which preset of a file holding several); `None`
    /// when a helper failed to answer for it.
    pub targets: fn(&[String]) -> Vec<Option<Vec<(String, String, Option<String>)>>>,
    /// The effects a preset file holds (`pick`: which preset; `size`: the layer size points
    /// scale to); `None` when no helper reads its kind of file.
    pub read: fn(&str, Option<&str>, [f64; 2]) -> Option<Result<Values, String>>,
}

static READER: OnceLock<PresetReader> = OnceLock::new();

/// Set by hosts that run effect helpers (once, at start).
pub fn set_reader(r: PresetReader) {
    let _ = READER.set(r);
}

pub(crate) fn reader() -> Option<&'static PresetReader> {
    READER.get()
}

/// The effects a preset file holds, built, and the preset values no parameter took.
pub(crate) struct Found {
    pub effects: Vec<PropGroup>,
    pub skipped: Vec<String>,
    /// A whole preset, in place of `effects`.
    pub preset: Option<serde_json::Value>,
}

/// `Some` when a helper reads `path`'s kind of file.
pub(crate) fn read(path: &str, pick: Option<&str>, size: [f64; 2]) -> Option<Result<Found, String>> {
    let (effects, mut skipped, preset) = match (reader()?.read)(path, pick, size)? {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };
    let built: Result<Vec<PropGroup>, String> = effects.into_iter().map(|(id, vals)| build(&id, vals, size, &mut skipped)).collect();
    Some(built.map(|effects| Found { effects, skipped, preset }))
}

/// Build effect `id` with `vals` set; the ids of values its parameters refused join `skipped`.
fn build(id: &str, vals: Vec<(String, V)>, size: [f64; 2], skipped: &mut Vec<String>) -> Result<PropGroup, String> {
    let spec = effectcraft_effects::find(id).ok_or_else(|| format!("the effect `{id}` is not loaded"))?;
    let mut g = effectcraft_effects::instantiate(spec, &mut Ids(&mut 0), spec.name, size);
    for (pid, v) in vals {
        match by_id(&mut g, &pid) {
            Some(pr) if std::mem::discriminant(&pr.value) == std::mem::discriminant(&v) => pr.value = v,
            _ => skipped.push(pid),
        }
    }
    Ok(g)
}

/// The property whose match id is `id`, at any depth. (`prop_mut` takes a display name first, so
/// a same-named setting in a sub-group could be found instead.)
fn by_id<'a>(g: &'a mut PropGroup, id: &str) -> Option<&'a mut Property> {
    g.children.iter_mut().find_map(|c| match c {
        Node::Prop(p) if p.match_id == id => Some(p),
        Node::Group(sub) => by_id(sub, id),
        Node::Prop(_) => None,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A stand-in helper: `.tp` files whose text is `fx:NAME` hold preset NAME of effect `x`, and
    /// `at:ID` ones the point `origin` of effect ID, a quarter across and half down the layer.
    pub(crate) fn fake_helper() {
        set_reader(PresetReader {
            extensions: || vec!["tp".into()],
            readers: || vec!["fake 1: tp".into()],
            targets: |paths| {
                paths
                    .iter()
                    .map(|p| {
                        // `fail:` stands for a helper that could not answer.
                        let t = std::fs::read_to_string(p).unwrap_or_default();
                        if t.starts_with("fail:") {
                            return None;
                        }
                        Some(t.strip_prefix("fx:").map(|n| vec![("x".into(), n.trim().to_string(), None)]).unwrap_or_default())
                    })
                    .collect()
            },
            read: |path, _, [w, h]| {
                let t = std::fs::read_to_string(path).ok()?;
                let id = t.strip_prefix("at:")?;
                Some(Ok((vec![(id.into(), vec![("origin".into(), V::Vec2([w * 0.25, h * 0.5]))])], vec![], None)))
            },
        });
    }

    #[test]
    fn values_land_on_the_parameter_id_not_a_same_named_one() {
        let mut n = 0;
        let mut ids = Ids(&mut n);
        let mut g = ids.group("fx", "FX");
        // A sub-group's setting is shown as "brightness" too, and comes first.
        let mut sub = ids.group("pc", "Pixel Chooser");
        sub.children.push(Property::new(ids.alloc(), "pc_brightness", "brightness", V::Scalar(0.0)).into());
        g.children.push(Node::Group(sub));
        g.children.push(Property::new(ids.alloc(), "brightness", "Brightness", V::Scalar(0.0)).into());
        if let Some(pr) = by_id(&mut g, "brightness") {
            pr.value = V::Scalar(10.0);
        }
        assert_eq!(g.get("brightness").map(|p| &p.value), Some(&V::Scalar(10.0)));
        assert_eq!(g.prop("pc/pc_brightness").map(|p| &p.value), Some(&V::Scalar(0.0)));
    }
}
