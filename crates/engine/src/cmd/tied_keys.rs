//! Keys selected on properties that a tie keeps equal (Global Light, an Essential Graphics link,
//! a master and its mirrors) are one selection on one property. Key commands edit it once, on one
//! of the selected properties, and `Session::edit` shares the result. Editing each separately and
//! comparing the copies afterwards cannot tell a key moved onto an identical one from a deletion.

use std::collections::{HashMap, HashSet};

use effectcraft_keyframe::key_at;
use effectcraft_project::{Comp, LayerId, Project, Uid, essential};
use effectcraft_time::Tick;

use super::anim::{light_of, tie_closure, tied_props, ties};
use crate::{ItemId, KeyRef};

pub(super) struct TiedKeys {
    /// The keys that are edited through another property: asked → (edited, whether their times
    /// differ by the layers' timing).
    shared: HashMap<KeyRef, (KeyRef, bool)>,
}

impl TiedKeys {
    pub fn new(proj: &Project, cid: ItemId, sel: &[KeyRef]) -> Self {
        let mut shared = HashMap::new();
        let Some(comp) = proj.comp(cid) else { return Self { shared } };
        let unlocked = |lid: LayerId| comp.layer(lid).is_some_and(|l| !l.switches.locked);
        // The tied group of each selected property, named by its lowest member.
        let mut group_of: HashMap<(LayerId, Uid), (LayerId, Uid)> = HashMap::new();
        let mut props: Vec<(LayerId, Uid)> = vec![];
        let mut seen = HashSet::new();
        for k in sel.iter().filter(|k| unlocked(k.layer)) {
            if seen.insert((k.layer, k.prop)) {
                props.push((k.layer, k.prop));
            }
        }
        if props.len() < 2 {
            return Self { shared };
        }
        // The first selected property of each group is the one edited.
        let mut homes: HashMap<(LayerId, Uid), (LayerId, Uid)> = HashMap::new();
        for &(lid, uid) in &props {
            if !group_of.contains_key(&(lid, uid)) {
                let start = ties(proj, (cid, lid, uid));
                if start.is_empty() {
                    continue;
                }
                let members: Vec<(LayerId, Uid)> = tie_closure(proj, start).into_iter().flat_map(|t| tied_props(proj, t)).map(|(_, l, u)| (l, u)).collect();
                let Some(name) = members.iter().copied().min() else { continue };
                group_of.extend(members.into_iter().map(|m| (m, name)));
            }
            if let Some(&name) = group_of.get(&(lid, uid)) {
                homes.entry(name).or_insert((lid, uid));
            }
        }
        let prop = |(l, u): (LayerId, Uid)| comp.layer(l).and_then(|l| l.props.find(u));
        for k in sel.iter().filter(|k| unlocked(k.layer)) {
            let own = (k.layer, k.prop);
            let Some(&home) = group_of.get(&own).and_then(|name| homes.get(name)) else { continue };
            if home == own {
                continue;
            }
            let (Some(a), Some(b)) = (prop(own), prop(home)) else { continue };
            // Global Light keys are the same in every layer's time.
            let light = light_of(proj, (cid, own.0, own.1)).is_some() && light_of(proj, (cid, home.0, home.1)).is_some();
            if !light && !essential::linkable(a, b) {
                continue;
            }
            let retimed = !light && k.layer != home.0;
            let at = if retimed { convert(comp, k.layer, home.0, k.time) } else { k.time };
            // The edited property's own key there (a stretched layer's time can be a tick off).
            let Some(key) = key_at(&b.keys, at).and_then(|i| b.keys.get(i)) else { continue };
            shared.insert(*k, (KeyRef { layer: home.0, prop: home.1, time: key.time }, retimed));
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
        match self.shared.get(&asked) {
            Some(&(home, true)) => convert(comp, asked.layer, home.layer, t),
            _ => t,
        }
    }

    /// Where `asked` is once the key edited for it is at `t`.
    pub fn asked_at(&self, comp: &Comp, asked: KeyRef, t: Tick) -> KeyRef {
        let time = match self.shared.get(&asked) {
            Some(&(home, true)) => convert(comp, home.layer, asked.layer, t),
            _ => t,
        };
        KeyRef { time, ..asked }
    }
}

/// Layer `from`'s time `t` as layer `to`'s time.
fn convert(comp: &Comp, from: LayerId, to: LayerId, t: Tick) -> Tick {
    match (comp.layer(from), comp.layer(to)) {
        (Some(a), Some(b)) => b.layer_time(a.comp_time(t)),
        _ => t,
    }
}
