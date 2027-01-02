//! What precomps' contents add to analysis keys, kept from one edit to the next.
//!
//! Every edit checks the key of every saved analysis, and writing out the contents of a large precomp
//! takes milliseconds, while most edits don't touch a precomp under an analysed layer. An edit copies the
//! comps it changes and leaves the others where they are, so whether the contents are still the ones
//! that were written is told by comparing pointers.

use std::collections::HashSet;
use std::sync::{Arc, Weak};

use effectcraft_project::{Comp, ItemId, ItemKind, Project};
use effectcraft_render::color::Pipe;

use super::{Text, fnv_on};

/// The contents written for the latest edits.
#[derive(Default)]
pub struct Precomps {
    /// What the edit under way asked for, and what the one before it did: older ones are forgotten.
    now: Vec<Contents>,
    earlier: Vec<Contents>,
    /// How often contents were written out.
    #[cfg(test)]
    pub(crate) written: usize,
}

/// One precomp's contents, and everything they were written from.
struct Contents {
    /// The hash of the key's text before the contents, and with them.
    before: u64,
    with: u64,
    /// The comp that holds the precomp layer, and its Enable Motion Blur switch.
    host: ItemId,
    blur: bool,
    item: ItemId,
    pipe: Pipe,
    /// The comps: `item` and those nested in it. Weak, so none is kept in memory, and no other comp can
    /// come to lie where one of them was.
    comps: Vec<(ItemId, Weak<Comp>)>,
    /// What else their layers show: footage and solids.
    items: Vec<(ItemId, Option<ItemKind>)>,
}

impl Precomps {
    /// Another edit is to be checked.
    pub(crate) fn next_edit(&mut self) {
        self.earlier = std::mem::take(&mut self.now);
    }

    /// The hash of a key's text that `before` is the hash of so far, with the contents of a layer in
    /// comp `host` that shows comp `item`.
    pub(super) fn hash_with(&mut self, before: u64, p: &Project, host: ItemId, item: ItemId) -> u64 {
        let same = |c: &Contents| c.before == before && c.host == host && c.item == item && c.unchanged_in(p);
        if let Some(c) = self.now.iter().find(|c| same(c)) {
            return c.with;
        }
        let c = match self.earlier.iter().position(same) {
            Some(i) => self.earlier.swap_remove(i),
            None => {
                #[cfg(test)]
                {
                    self.written += 1;
                }
                Contents::write(before, p, host, item)
            }
        };
        let with = c.with;
        self.now.push(c);
        with
    }
}

impl Contents {
    fn write(before: u64, p: &Project, host: ItemId, item: ItemId) -> Contents {
        let blur = host_blur(p, host);
        let mut text = Text::new();
        let written = text.precomp_contents(p, host, item, blur);
        let layers = written.iter().filter_map(|id| comp(p, *id)).flat_map(|c| c.layers.iter());
        // (a comp too deep to be written is only among the sources)
        let read: HashSet<ItemId> = layers.filter_map(|l| l.source.item()).chain(written.iter().copied()).collect();
        let (mut comps, mut items) = (vec![], vec![]);
        for id in read {
            match comp(p, id) {
                Some(c) => comps.push((id, Arc::downgrade(c))),
                None => items.push((id, p.item(id).map(|i| i.kind.clone()))),
            }
        }
        Contents { before, with: fnv_on(before, &text.0), host, blur, item, pipe: Pipe::of(&p.settings), comps, items }
    }

    /// Whether writing them out of `p` gives the same text again.
    fn unchanged_in(&self, p: &Project) -> bool {
        self.blur == host_blur(p, self.host)
            && self.pipe == Pipe::of(&p.settings)
            && self.comps.iter().all(|(id, was)| comp(p, *id).is_some_and(|c| std::ptr::eq(Arc::as_ptr(c), was.as_ptr())))
            && self.items.iter().all(|(id, was)| p.item(*id).map(|i| &i.kind) == was.as_ref())
    }
}

/// An analysis renders with Switches Affect Nested Comps on, whatever the preference
/// (`offload::analysis_opts`): the switch of the comp with the analysed layer decides at every depth.
fn host_blur(p: &Project, host: ItemId) -> bool {
    p.comp(host).is_some_and(|c| c.enable_motion_blur)
}

fn comp(p: &Project, id: ItemId) -> Option<&Arc<Comp>> {
    match p.item(id).map(|i| &i.kind) {
        Some(ItemKind::Comp(c)) => Some(c),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use effectcraft_color::Label;
    use effectcraft_project::{ColorSpace, Footage, LayerSource, Solid, build};
    use effectcraft_time::{FrameRate, Tick};

    use super::super::{MAX_NESTING, analysis_key, analysis_key_of, signature};
    use super::*;

    /// The key of `host`'s first layer after another edit: the one that would be written anew.
    fn key(precomps: &mut Precomps, p: &Project, host: ItemId) -> String {
        precomps.next_edit();
        let layer = &p.comp(host).unwrap().layers[0];
        let key = analysis_key_of(signature(p, host, layer), p, host, layer, 1, precomps);
        assert_eq!(key, analysis_key(p, host, layer, 1), "written anew");
        key
    }

    /// One change to each thing that contents are written from: the ones kept from before it don't
    /// answer for what is there after it.
    #[test]
    fn kept_contents_answer_only_while_they_would_be_written_the_same() {
        let mut p = Project::default();
        let mut add = |name: &str, kind: ItemKind| p.add_item(name, Label::None, None, kind);
        let clip = Footage { path: "clip.mov".into(), color_profile: Some(ColorSpace::Rec2100Hlg), tone_map_hdr: true, ..Default::default() };
        let clip = add("Clip", ItemKind::Footage(clip));
        let solid = add("Solid", ItemKind::Solid(Solid { color: [1.0; 3], width: 64, height: 36, pixel_aspect: 1.0 }));
        let mut comp = |name: &str| add(name, ItemKind::Comp(Arc::new(Comp::new(64, 36, FrameRate::FPS_25, Tick::from_seconds_f64(2.0)))));
        let (inner, outer, main) = (comp("Inner"), comp("Outer"), comp("Main"));
        // Main shows Outer, which shows the solid and Inner, which shows the clip.
        for (comp, source) in [
            (inner, LayerSource::Footage { item: clip }),
            (outer, LayerSource::Comp { item: inner }),
            (outer, LayerSource::Solid { item: solid }),
            (main, LayerSource::Comp { item: outer }),
        ] {
            let c = p.comp(comp).cloned().unwrap();
            let mut layer = build::layer(&mut p, &c, "Layer", source, (64, 36), None);
            layer.switches.motion_blur = true;
            p.comp_mut(comp).unwrap().layers.push(layer);
        }

        let mut precomps = Precomps::default();
        let mut key = |p: &Project, host: ItemId| key(&mut precomps, p, host);
        let first = key(&p, main);
        // The same layer in another comp, whose switch differs.
        let mut other = p.comp(main).cloned().unwrap();
        other.enable_motion_blur ^= true;
        let other = p.add_item("Other", Label::None, None, ItemKind::Comp(Arc::new(other)));
        assert_ne!(key(&p, other), first);

        let changes: [(&str, fn(&mut Project, [ItemId; 5])); 6] = [
            ("a layer of the precomp", |p, [_, _, outer, ..]| p.comp_mut(outer).unwrap().layers[0].stretch = 50.0),
            ("a layer of the precomp in it", |p, [_, inner, ..]| p.comp_mut(inner).unwrap().layers[0].stretch = 50.0),
            ("a clip", |p, [clip, ..]| {
                if let ItemKind::Footage(f) = &mut p.item_mut(clip).unwrap().kind {
                    f.path = "other.mov".into();
                }
            }),
            ("a solid", |p, [.., solid]| {
                if let ItemKind::Solid(s) = &mut p.item_mut(solid).unwrap().kind {
                    s.color = [0.0; 3];
                }
            }),
            ("the working space", |p, _| p.settings.working_space = Some(ColorSpace::Rec2100Hlg)),
            ("the motion blur of the comp around it", |p, [_, _, _, main, _]| p.comp_mut(main).unwrap().enable_motion_blur ^= true),
        ];
        for (what, change) in changes {
            let mut changed = p.clone();
            change(&mut changed, [clip, inner, outer, main, solid]);
            assert_ne!(key(&changed, main), first, "{what}");
            assert_eq!(key(&p, main), first, "{what}, undone");
        }
    }

    #[test]
    fn kept_contents_follow_a_comp_too_deep_to_be_written() {
        let mut p = Project::default();
        let comp = Comp::new(64, 36, FrameRate::FPS_25, Tick::from_seconds_f64(2.0));
        let comps: Vec<ItemId> = (0..MAX_NESTING + 2).map(|_| p.add_item("Comp", Label::None, None, ItemKind::Comp(Arc::new(comp.clone())))).collect();
        for pair in comps.windows(2) {
            let layer = build::layer(&mut p, &comp, "Layer", LayerSource::Comp { item: pair[1] }, (64, 36), None);
            p.comp_mut(pair[0]).unwrap().layers.push(layer);
        }
        let mut precomps = Precomps::default();
        let first = key(&mut precomps, &p, comps[0]);
        p.items.remove(&comps[MAX_NESTING + 1]);
        assert_ne!(key(&mut precomps, &p, comps[0]), first);
    }
}
