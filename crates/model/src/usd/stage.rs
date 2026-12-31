//! One layer's prims as a scene reads them: joined with what they reference, placed by their
//! transform operations, and shader inputs followed to where their value comes from.

use std::collections::HashMap;

use craft_usd::scene::{Layer, PrimSpec, Prop, Specifier, Val};

use super::warn;
use crate::{Mat4, quat_matrix, vec3};

/// Most specs joined into one prim (a chain of references).
const MAX_SPECS: usize = 1024;
/// Most connections followed from a shader input to its value.
const MAX_CONNECTIONS: usize = 32;

/// A composed prim: its specs in the layer, strongest first (its own, then those of the prims it
/// references).
pub(super) type Prim = Vec<usize>;

/// What feeds a shader input.
pub(super) enum Input<'a> {
    Missing,
    Numbers(&'a [f64]),
    Text(&'a str),
    /// A shader node, and the output of it that is connected.
    Node(Prim, String),
}

pub(super) struct Stage<'a> {
    layer: &'a Layer,
    by_path: HashMap<&'a str, usize>,
    found: HashMap<String, Option<Prim>>,
    pub(super) warnings: Vec<String>,
}

impl<'a> Stage<'a> {
    pub(super) fn new(layer: &'a Layer) -> Stage<'a> {
        let by_path = layer.prims.iter().enumerate().map(|(i, p)| (p.path.as_str(), i)).collect();
        Stage { layer, by_path, found: HashMap::new(), warnings: layer.warnings.clone() }
    }

    /// The pseudo-root, which holds the top prims.
    pub(super) fn root(&self) -> Prim {
        vec![0]
    }

    /// Stage space to +Y up.
    pub(super) fn to_y_up(&self) -> Mat4 {
        match self.layer.up_axis.as_deref() {
            Some("Z" | "z") => Mat4::rotate_x(-90.0),
            _ => Mat4::IDENTITY,
        }
    }

    fn specs<'s>(&'s self, prim: &'s [usize]) -> impl Iterator<Item = &'a PrimSpec> + 's {
        prim.iter().filter_map(|&i| self.layer.prims.get(i))
    }

    /// `specs` with, after each, the specs its references name.
    fn joined(&mut self, specs: &[usize]) -> Prim {
        let mut prim = Prim::new();
        let mut next: Vec<usize> = specs.iter().rev().copied().collect();
        while let Some(i) = next.pop() {
            if prim.contains(&i) || prim.len() >= MAX_SPECS {
                continue;
            }
            prim.push(i);
            let Some(spec) = self.layer.prims.get(i) else { continue };
            for r in spec.references.iter().rev() {
                match self.by_path.get(r.as_str()) {
                    Some(&target) => next.push(target),
                    None => warn(&mut self.warnings, format!("a reference to `{r}`, which the file does not hold, was left out")),
                }
            }
        }
        prim
    }

    /// The prims below `prim`, in the file's order.
    pub(super) fn children(&mut self, prim: &[usize]) -> Vec<Prim> {
        let mut groups: Vec<Vec<usize>> = Vec::new();
        let mut group_of: HashMap<&str, usize> = HashMap::new();
        for spec in self.specs(prim) {
            for &i in &spec.children {
                let Some(child) = self.layer.prims.get(i) else { continue };
                let group = *group_of.entry(&child.name).or_insert(groups.len());
                match groups.get_mut(group) {
                    Some(g) => g.push(i),
                    None => groups.push(vec![i]),
                }
            }
        }
        groups.iter().map(|g| self.joined(g)).collect()
    }

    /// The prim at `path`, looked up through references.
    pub(super) fn prim_at(&mut self, path: &str) -> Option<Prim> {
        if let Some(found) = self.found.get(path) {
            return found.clone();
        }
        let mut at = Some(self.root());
        for name in path.split('/').filter(|n| !n.is_empty()) {
            at = at.and_then(|prim| {
                let named: Vec<usize> =
                    self.specs(&prim).flat_map(|s| &s.children).copied().filter(|&i| self.layer.prims.get(i).is_some_and(|c| c.name == name)).collect();
                (!named.is_empty()).then(|| self.joined(&named))
            });
        }
        self.found.insert(path.to_string(), at.clone());
        at
    }

    pub(super) fn name(&self, prim: &[usize]) -> String {
        self.specs(prim).next().map(|s| s.name.clone()).unwrap_or_default()
    }

    pub(super) fn type_name(&self, prim: &[usize]) -> &'a str {
        self.specs(prim).map(|s| s.type_name.as_str()).find(|t| !t.is_empty()).unwrap_or_default()
    }

    /// The names of the prim's properties, sorted, with their types.
    pub(super) fn properties(&self, prim: &[usize]) -> Vec<(&'a str, &'a str)> {
        let mut all: Vec<_> = self.specs(prim).flat_map(|s| s.props.iter()).map(|(name, p)| (name.as_str(), p.type_name.as_str())).collect();
        all.sort_unstable();
        all.dedup_by_key(|p| p.0);
        all
    }

    pub(super) fn prop(&self, prim: &[usize], name: &str) -> Option<&'a Prop> {
        self.specs(prim).filter_map(|s| s.props.get(name)).find(|p| p.value.is_some())
    }

    pub(super) fn numbers(&self, prim: &[usize], name: &str) -> Option<&'a [f64]> {
        match self.prop(prim, name)?.value.as_ref()? {
            Val::Num(v) => Some(v),
            _ => None,
        }
    }

    pub(super) fn number(&self, prim: &[usize], name: &str) -> Option<f64> {
        self.numbers(prim, name)?.first().copied().filter(|v| v.is_finite())
    }

    pub(super) fn text(&self, prim: &[usize], name: &str) -> Option<&'a str> {
        match self.prop(prim, name)?.value.as_ref()? {
            Val::Tok(v) => v.first().map(String::as_str),
            _ => None,
        }
    }

    pub(super) fn targets(&self, prim: &[usize], name: &str) -> &'a [String] {
        match self.prop(prim, name).and_then(|p| p.value.as_ref()) {
            Some(Val::Path(v)) => v,
            _ => &[],
        }
    }

    /// The path of the material bound to the prim itself.
    pub(super) fn binding(&self, prim: &[usize]) -> Option<&'a str> {
        ["material:binding", "material:binding:preview", "material:binding:full"].iter().find_map(|n| self.targets(prim, n).first()).map(String::as_str)
    }

    /// Whether the prim is part of the finished picture: defined, active, not hidden, and
    /// neither a guide nor the stand-in for a prim that is.
    pub(super) fn is_shown(&self, prim: &[usize]) -> bool {
        let own = self.specs(prim).next();
        own.is_some_and(|s| s.specifier != Specifier::Class)
            && self.specs(prim).any(|s| s.specifier == Specifier::Def)
            && self.specs(prim).find_map(|s| s.active) != Some(false)
            && self.text(prim, "visibility") != Some("invisible")
            && !matches!(self.text(prim, "purpose"), Some("guide" | "proxy"))
    }

    /// The prim's placement in its parent, and whether it leaves the parents' placement out.
    pub(super) fn placement(&mut self, prim: &[usize]) -> (Mat4, bool) {
        let order = match self.prop(prim, "xformOpOrder").and_then(|p| p.value.as_ref()) {
            Some(Val::Tok(order)) => order.as_slice(),
            _ => &[],
        };
        let (mut placed, mut reset) = (Mat4::IDENTITY, false);
        for op in order {
            if op == "!resetXformStack!" {
                (placed, reset) = (Mat4::IDENTITY, true);
                continue;
            }
            let (name, inverted) = op.strip_prefix("!invert!").map_or((op.as_str(), false), |n| (n, true));
            let kind = name.split(':').nth(1).unwrap_or_default();
            let step = self.numbers(prim, name).and_then(|v| operation(kind, v));
            let step = if inverted { step.and_then(|m| m.inverse()) } else { step };
            match step.filter(|m| m.0.as_flattened().iter().all(|v| v.is_finite())) {
                Some(step) => placed = placed * step,
                None => warn(&mut self.warnings, format!("the transform `{name}` could not be read and was left out")),
            }
        }
        (placed, reset)
    }

    /// Follow the input `name` of a shader, node graph or material to its value or the node that
    /// computes it.
    pub(super) fn input(&mut self, prim: &[usize], name: &str) -> Input<'a> {
        let (mut prim, mut name) = (prim.to_vec(), name.to_string());
        for _ in 0..MAX_CONNECTIONS {
            let Some(source) = self.specs(&prim).filter_map(|s| s.props.get(&name)).find_map(|p| p.connect.as_deref()) else {
                return match self.prop(&prim, &name).and_then(|p| p.value.as_ref()) {
                    Some(Val::Num(v)) => Input::Numbers(v),
                    Some(Val::Tok(v)) => v.first().map_or(Input::Missing, |t| Input::Text(t)),
                    _ => Input::Missing,
                };
            };
            let Some((path, attribute)) = source.split_once('.') else { return Input::Missing };
            let Some(target) = self.prim_at(path) else { return Input::Missing };
            // A node graph or material passes values through; a shader computes its outputs.
            if attribute.starts_with("outputs:") && self.type_name(&target) == "Shader" {
                return Input::Node(target, attribute.trim_start_matches("outputs:").to_string());
            }
            (prim, name) = (target, attribute.to_string());
        }
        Input::Missing
    }

    /// The text an input holds, through its connections.
    pub(super) fn input_text(&mut self, prim: &[usize], name: &str) -> Option<&'a str> {
        match self.input(prim, name) {
            Input::Text(t) => Some(t),
            _ => None,
        }
    }

    /// The numbers an input holds, through its connections.
    pub(super) fn input_numbers(&mut self, prim: &[usize], name: &str) -> Option<&'a [f64]> {
        match self.input(prim, name) {
            Input::Numbers(v) => Some(v),
            _ => None,
        }
    }
}

/// The matrix of one transform operation (`translate`, `rotateXYZ`…) from its value.
fn operation(kind: &str, v: &[f64]) -> Option<Mat4> {
    let turn = |axis: u8, degrees: f64| match axis {
        b'X' => Mat4::rotate_x(degrees),
        b'Y' => Mat4::rotate_y(degrees),
        _ => Mat4::rotate_z(degrees),
    };
    match (kind, v) {
        ("translate", [x, y, z, ..]) => Some(Mat4::translate(vec3(*x, *y, *z))),
        ("scale", [x, y, z, ..]) => Some(Mat4::scale(vec3(*x, *y, *z))),
        ("orient", [w, x, y, z, ..]) => Some(quat_matrix([*x, *y, *z, *w])),
        // Written by rows for row vectors, so its rows are our columns.
        ("transform", m) => {
            let m: &[f64; 16] = m.get(..16)?.try_into().ok()?;
            let mut out = Mat4::IDENTITY;
            for (i, v) in m.iter().enumerate() {
                out.0[i % 4][i / 4] = *v;
            }
            Some(out)
        }
        (_, v) => {
            let axes = kind.strip_prefix("rotate")?.as_bytes();
            if !axes.iter().all(|a| (b'X'..=b'Z').contains(a)) {
                return None;
            }
            match (axes, v) {
                ([axis], [degrees, ..]) => Some(turn(*axis, *degrees)),
                // The angles are given for X, Y and Z; the name says which turn comes first.
                ([a, b, c], [x, y, z, ..]) => {
                    let angle = |axis: u8| [*x, *y, *z][usize::from(axis - b'X')];
                    Some(turn(*c, angle(*c)) * turn(*b, angle(*b)) * turn(*a, angle(*a)))
                }
                _ => None,
            }
        }
    }
}
