//! Keys selected on properties that a tie keeps equal (Global Light, an Essential Graphics link,
//! a master and its mirrors) are one selection on one property. Key commands edit it once, on one
//! of the selected properties, and `Session::edit` shares the result. Editing each separately and
//! comparing the copies afterwards cannot tell a key moved onto an identical one from a deletion.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use effectcraft_keyframe::key_at;
use effectcraft_project::{Comp, LayerId, Project, Uid, essential};
use effectcraft_time::Tick;

use super::anim::{Tie, tied_props, ties};
use crate::{ItemId, KeyRef};

type Prop = (LayerId, Uid);
/// The layer changes (from, to) on the way from the edited property to a tied one. Only a link
/// converts key times between layers: Global Light and mirrors keep them as they are.
type Path = Rc<[(LayerId, LayerId)]>;

pub(super) struct TiedKeys {
    /// The keys that are edited through another property: asked → (edited, path to the asked one).
    shared: HashMap<KeyRef, (KeyRef, Path)>,
}

/// When `Session::edit` syncs a tie.
fn pass(tie: Tie) -> usize {
    match tie {
        Tie::Light(..) => 0,
        Tie::Control(..) => 1,
        Tie::Mirrored(..) => 2,
    }
}

/// Every property an edit of `home` reaches in one `Session::edit`, which syncs each kind of tie
/// once, in the order of [`pass`].
fn reached_from(proj: &Project, cid: ItemId, home: Prop) -> HashMap<Prop, Path> {
    let mut reached: HashMap<Prop, Path> = HashMap::from([(home, Path::from([]))]);
    for now in 0..3 {
        let from: Vec<(Prop, Path)> = reached.iter().map(|(p, path)| (*p, path.clone())).collect();
        let mut done = HashSet::new();
        for ((lid, uid), path) in from {
            for tie in ties(proj, (cid, lid, uid)).into_iter().filter(|t| pass(*t) == now) {
                if !done.insert(tie) {
                    continue;
                }
                for (_, l, u) in tied_props(proj, tie) {
                    reached.entry((l, u)).or_insert_with(|| match tie {
                        Tie::Control(..) if l != lid => path.iter().copied().chain([(lid, l)]).collect(),
                        _ => path.clone(),
                    });
                }
            }
        }
    }
    reached
}

impl TiedKeys {
    pub fn new(proj: &Project, cid: ItemId, sel: &[KeyRef]) -> Self {
        let mut shared = HashMap::new();
        let Some(comp) = proj.comp(cid) else { return Self { shared } };
        let unlocked = |lid: LayerId| comp.layer(lid).is_some_and(|l| !l.switches.locked);
        let mut props: Vec<(usize, Prop)> = vec![];
        let mut seen = HashSet::new();
        for k in sel {
            if seen.insert((k.layer, k.prop))
                && unlocked(k.layer)
                && let Some(first) = ties(proj, (cid, k.layer, k.prop)).into_iter().map(pass).min()
            {
                props.push((first, (k.layer, k.prop)));
            }
        }
        if props.len() < 2 {
            return Self { shared };
        }
        // Edit the property whose ties sync first: its change gets the furthest. One it doesn't
        // reach is edited on its own.
        props.sort_by_key(|p| p.0);
        let mut homes: HashMap<Prop, (Prop, Path)> = HashMap::new();
        for &(_, home) in &props {
            if homes.contains_key(&home) {
                continue;
            }
            let reached = reached_from(proj, cid, home);
            for (_, p) in &props {
                if let Some(path) = reached.get(p) {
                    homes.entry(*p).or_insert_with(|| (home, path.clone()));
                }
            }
        }
        let prop = |(l, u): Prop| comp.layer(l).and_then(|l| l.props.find(u));
        for k in sel {
            let own = (k.layer, k.prop);
            let Some((home, path)) = homes.get(&own).filter(|(home, _)| *home != own) else { continue };
            let (Some(a), Some(b)) = (prop(own), prop(*home)) else { continue };
            if !path.is_empty() && !essential::linkable(a, b) {
                continue;
            }
            // The edited property's own key there (a stretched layer's time can be a tick off).
            let Some(key) = key_at(&b.keys, back(comp, path, k.time)).and_then(|i| b.keys.get(i)) else { continue };
            shared.insert(*k, (KeyRef { layer: home.0, prop: home.1, time: key.time }, path.clone()));
        }
        Self { shared }
    }

    /// The key edited for `asked`.
    pub fn edited(&self, asked: KeyRef) -> KeyRef {
        self.shared.get(&asked).map_or(asked, |s| s.0)
    }

    /// The keys to edit for `sel`, each once, in `sel`'s order.
    pub fn edited_keys(&self, sel: &[KeyRef]) -> Vec<KeyRef> {
        let mut seen = HashSet::new();
        sel.iter().map(|k| self.edited(*k)).filter(|k| seen.insert(*k)).collect()
    }

    /// A time in `asked`'s layer as a time of the key edited for it.
    pub fn to_edited(&self, comp: &Comp, asked: KeyRef, t: Tick) -> Tick {
        self.shared.get(&asked).map_or(t, |(_, path)| back(comp, path, t))
    }

    /// Where `asked` is once the key edited for it is at `t`.
    pub fn asked_at(&self, comp: &Comp, asked: KeyRef, t: Tick) -> KeyRef {
        let time = self.shared.get(&asked).map_or(t, |(_, path)| path.iter().fold(t, |t, &(from, to)| convert(comp, from, to, t)));
        KeyRef { time, ..asked }
    }
}

/// The time at the start of `path` of the time `t` at its end.
fn back(comp: &Comp, path: &Path, t: Tick) -> Tick {
    path.iter().rev().fold(t, |t, &(from, to)| convert(comp, to, from, t))
}

/// Layer `from`'s time `t` as layer `to`'s time.
fn convert(comp: &Comp, from: LayerId, to: LayerId, t: Tick) -> Tick {
    match (comp.layer(from), comp.layer(to)) {
        (Some(a), Some(b)) => b.layer_time(a.comp_time(t)),
        _ => t,
    }
}
