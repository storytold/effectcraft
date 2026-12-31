//! The movement of one node of a scene: which clips move it and where it is at a time.
//!
//! A model layer plays one clip, but exporters such as Blender's can write one clip per object,
//! so a scene's camera and the things it films often move in clips of their own.
//! [`Model::node_motion`] therefore picks a clip for each node on the way from the root.

use effectcraft_geom::Mat4;

use crate::{Channel, ChannelPath, Interp, Model, trs};

/// A node's path from the root, each step with the clip that moves it.
#[derive(Clone, Debug)]
pub struct NodeMotion<'m> {
    steps: Vec<Step<'m>>,
}

#[derive(Clone, Debug)]
struct Step<'m> {
    index: usize,
    node: &'m crate::Node,
    clip: Option<usize>,
    channels: Vec<&'m Channel>,
}

impl Channel {
    /// Whether the channel takes more than one value, beyond rounding: however small a move is,
    /// what it hangs from can enlarge it.
    fn moves(&self) -> bool {
        let w = if self.path == ChannelPath::Rotation { 4 } else { 3 };
        let spline = self.interp == Interp::CubicSpline;
        let stride = if spline { 3 * w } else { w };
        let mut keys = self.values.chunks_exact(stride).take(self.times.len());
        let Some(first) = keys.next() else { return false };
        let size = |k: &[f32]| k.iter().fold(0.0f32, |m, v| m.max(v.abs()));
        keys.any(|k| k.iter().zip(first).any(|(a, b)| (a - b).abs() > 1e-6 * size(k).max(size(first))))
            || spline && self.times.len() > 1 && first[..w].iter().chain(&first[2 * w..]).any(|v| *v != 0.0)
    }
}

impl Model {
    /// Whether each node is part of the scene, with its parent.
    pub fn reached(&self) -> Vec<Option<Option<usize>>> {
        let mut out = vec![None; self.nodes.len()];
        let mut stack: Vec<(usize, Option<usize>)> = self.roots.iter().map(|&r| (r, None)).collect();
        while let Some((i, parent)) = stack.pop() {
            let Some(slot) = out.get_mut(i).filter(|s| s.is_none()) else { continue };
            *slot = Some(parent);
            stack.extend(self.nodes[i].children.iter().map(|&c| (c, Some(i))));
        }
        out
    }

    /// The objects of the scene, in node order: the nodes that show a mesh, each with a name that
    /// no other has.
    pub fn objects(&self) -> Vec<(usize, String)> {
        let mut used = std::collections::HashSet::new();
        let reached = self.reached();
        let shown = self.nodes.iter().enumerate().filter(|(i, n)| reached[*i].is_some() && n.mesh.is_some_and(|m| m < self.meshes.len()));
        shown
            .map(|(i, n)| {
                let name = if n.name.trim().is_empty() { format!("Object {}", i + 1) } else { n.name.clone() };
                let unique = (1..).map(|k| if k == 1 { name.clone() } else { format!("{name} {k}") }).find(|c| !used.contains(c)).unwrap_or(name);
                used.insert(unique.clone());
                (i, unique)
            })
            .collect()
    }

    /// The movement of each of `nodes` while a layer plays clip `playing` (`None`: the rest pose,
    /// in which nothing moves). A step that `playing` leaves still takes the first clip that
    /// moves it. Nodes outside the scene are left out.
    pub fn node_motion(&self, nodes: impl IntoIterator<Item = usize>, playing: Option<usize>) -> Vec<(usize, NodeMotion<'_>)> {
        let reached = self.reached();
        // The clips that move each node, in file order.
        let mut movers: Vec<Vec<usize>> = vec![vec![]; self.nodes.len()];
        for (ci, clip) in self.animations.iter().enumerate() {
            for ch in clip.channels.iter().filter(|c| c.moves()) {
                if let Some(m) = movers.get_mut(ch.node).filter(|m| m.last() != Some(&ci)) {
                    m.push(ci);
                }
            }
        }
        let playing = playing.filter(|c| *c < self.animations.len());
        let step = |i: usize| {
            let clip = playing.map(|p| if movers[i].contains(&p) { p } else { movers[i].first().copied().unwrap_or(p) });
            let channels = clip.map_or(vec![], |c| self.animations[c].channels.iter().filter(|ch| ch.node == i).collect());
            Step { index: i, node: &self.nodes[i], clip: clip.filter(|c| movers[i].contains(c)), channels }
        };
        nodes
            .into_iter()
            .filter_map(|n| {
                let mut at = (*reached.get(n)?)?;
                let mut steps = vec![step(n)];
                while let Some(p) = at {
                    steps.push(step(p));
                    at = reached[p].flatten();
                }
                steps.reverse();
                Some((n, NodeMotion { steps }))
            })
            .collect()
    }
}

impl<'m> NodeMotion<'m> {
    /// The movement relative to `ancestor`, a node on the way to this one (`None`: as it is).
    pub fn below(&self, ancestor: Option<usize>) -> NodeMotion<'m> {
        let from = ancestor.and_then(|a| self.steps.iter().position(|s| s.index == a)).map_or(0, |i| i + 1);
        NodeMotion { steps: self.steps[from..].to_vec() }
    }

    /// The clips that move the node (none: it stays where it is).
    pub fn clips(&self) -> impl Iterator<Item = usize> + '_ {
        // A node given by a matrix takes no animation.
        self.steps.iter().filter(|s| s.node.matrix.is_none()).filter_map(|s| s.clip)
    }

    /// Node → model space, with each clip at the time (seconds) that `time` gives for it.
    pub fn world(&self, time: &dyn Fn(usize) -> f64) -> Mat4 {
        self.steps.iter().fold(Mat4::IDENTITY, |parent, s| {
            let t = s.clip.map_or(0.0, time);
            let (mut p, mut q, mut k) = (s.node.translation, s.node.rotation, s.node.scale);
            for ch in &s.channels {
                let Some(v) = ch.sample(t) else { continue };
                match ch.path {
                    ChannelPath::Translation => p = [v[0], v[1], v[2]],
                    ChannelPath::Rotation => q = v,
                    ChannelPath::Scale => k = [v[0], v[1], v[2]],
                }
            }
            parent * s.node.matrix.unwrap_or_else(|| trs(p, q, k))
        })
    }
}
