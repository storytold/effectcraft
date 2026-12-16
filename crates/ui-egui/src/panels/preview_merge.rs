//! Taking a dialog's Preview back without taking other edits with it.
//!
//! A previewing dialog (Camera, Light, Solid, Composition Settings, the Gradient Editor) puts the
//! project and undo history back to a checkpoint when it is cancelled or Preview goes off. If the
//! project changed in the meantime for another reason (a camera analysis finishing, a script, the
//! control channel), swapping the checkpoint in would throw that edit away. This module undoes
//! only what the preview did: a three-way merge of the checkpoint (before the preview), the project
//! right after the preview (`Applied`) and the project now. Whatever the preview did not touch
//! stays as it is now; what only the preview touched goes back to the checkpoint; what both touched
//! keeps the other edit. Layers are merged property by property, so an edit to one property of a
//! layer the preview also changed does not keep the preview's other properties.

use std::collections::BTreeSet;
use std::sync::Arc;

use effectcraft_engine::commands::text_edit::active_editor_snapshot;
use effectcraft_engine::project::{Comp, Item, ItemId, ItemKind, Layer, Node, Project, PropGroup};

use crate::EffectcraftApp;
use crate::panels::layer_styles_dialog::{Checkpoint, restore};

/// The project right after a preview was applied, and the undo depth then.
#[derive(Clone)]
pub(crate) struct Applied {
    project: Arc<Project>,
    undo_len: usize,
}

impl std::fmt::Debug for Applied {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Applied").field("undo_len", &self.undo_len).finish_non_exhaustive()
    }
}

impl Applied {
    /// The project is still what the preview made.
    pub(crate) fn is_current(&self, app: &EffectcraftApp) -> bool {
        Arc::ptr_eq(&self.project, &app.session.project)
    }
}

/// Note the project as the preview that has just been applied left it.
pub(crate) fn applied(app: &EffectcraftApp) -> Applied {
    Applied { project: app.session.project.clone(), undo_len: app.session.history.undo.len() }
}

/// Put the project back as `checkpoint` has it, minus nothing but the preview: when the project is
/// still what the preview made (or nothing says what that was) the checkpoint is simply restored.
/// When the preview is no longer in the project (an Undo took it out) nothing changes.
pub(crate) fn rollback(app: &mut EffectcraftApp, checkpoint: Checkpoint, applied: Option<&Applied>) {
    let Some(applied) = applied.filter(|a| !a.is_current(app)) else {
        restore(app, checkpoint);
        return;
    };
    let merged = merge(&checkpoint.project, &applied.project, &app.session.project);
    if merged == *app.session.project {
        return;
    }
    if merged == *checkpoint.project {
        restore(app, checkpoint);
        return;
    }
    // One step for what was done meanwhile, from the project before the dialog: Undo takes it back.
    let label = app.session.history.undo.get(applied.undo_len).map(|(label, _)| label.clone()).unwrap_or_else(|| "Edit".to_string());
    let mut history = checkpoint.history;
    history.undo.push((label, checkpoint.project));
    history.redo.clear();
    history.merge_key = None;
    let edited = active_editor_snapshot(&app.session);
    app.session.project = Arc::new(merged);
    app.session.history = history;
    app.session.sanitize_after_replacement(edited.as_ref());
    app.session.bump();
}

/// `now` without the changes between `before` and `after`, keeping any other change.
fn merge(before: &Project, after: &Project, now: &Project) -> Project {
    let mut merged = now.clone();
    let ids: BTreeSet<ItemId> = before.items.keys().chain(after.items.keys()).chain(now.items.keys()).copied().collect();
    for id in ids {
        match item(before.items.get(&id), after.items.get(&id), now.items.get(&id)) {
            Some(it) => {
                merged.items.insert(id, it);
            }
            None => {
                merged.items.remove(&id);
            }
        }
    }
    merged
}

/// The three-way choice for one value: untouched by the preview keeps `now`, touched only by the
/// preview goes back to `before`, touched by both is `both`.
fn pick<T: PartialEq + Clone>(before: Option<&T>, after: Option<&T>, now: Option<&T>, both: impl FnOnce() -> Option<T>) -> Option<T> {
    if after == before {
        now.cloned()
    } else if now == after {
        before.cloned()
    } else {
        both()
    }
}

fn item(before: Option<&Item>, after: Option<&Item>, now: Option<&Item>) -> Option<Item> {
    pick(before, after, now, || {
        if let (Some(b), Some(a), Some(n)) = (before, after, now)
            && let (ItemKind::Comp(bc), ItemKind::Comp(ac), ItemKind::Comp(nc)) = (&b.kind, &a.kind, &n.kind)
        {
            let mut merged = n.clone();
            // Name, folder and the like: only a preview that changed the item itself and nothing else
            // is taken back; the comp's own contents are merged below.
            merged.kind = ItemKind::Comp(Arc::new(comp(bc, ac, nc)));
            return Some(merged);
        }
        now.cloned()
    })
}

fn comp(before: &Comp, after: &Comp, now: &Comp) -> Comp {
    let mut merged = own(before, after, now, |c| Comp { layers: Default::default(), ..c.clone() });
    merged.layers = ordered(&layers(before), &layers(after), &layers(now), |l| l.id, layer).into();
    merged
}

fn layer(before: Option<&Layer>, after: Option<&Layer>, now: Option<&Layer>) -> Option<Layer> {
    pick(before, after, now, || match (before, after, now) {
        (Some(b), Some(a), Some(n)) => {
            let mut merged = own(b, a, n, |l| Layer { props: PropGroup { children: vec![], ..l.props.clone() }, ..l.clone() });
            merged.props.children = children(&b.props, &a.props, &n.props);
            Some(merged)
        }
        _ => now.cloned(),
    })
}

fn node(before: Option<&Node>, after: Option<&Node>, now: Option<&Node>) -> Option<Node> {
    pick(before, after, now, || match (before, after, now) {
        (Some(Node::Group(b)), Some(Node::Group(a)), Some(Node::Group(n))) => {
            let mut merged = own(b, a, n, |g| PropGroup { children: vec![], ..g.clone() });
            merged.children = children(b, a, n);
            Some(Node::Group(merged))
        }
        _ => now.cloned(),
    })
}

/// The three-way choice for what a thing holds besides its parts (a comp without its layers, a
/// layer or group without its properties), keeping the other edit when both changed it.
fn own<T: PartialEq>(before: &T, after: &T, now: &T, bare: impl Fn(&T) -> T) -> T {
    let (before, after, now) = (bare(before), bare(after), bare(now));
    if after != before && now == after { before } else { now }
}

fn children(before: &PropGroup, after: &PropGroup, now: &PropGroup) -> Vec<Node> {
    ordered(&nodes(before), &nodes(after), &nodes(now), Node::uid, node)
}

fn layers(c: &Comp) -> Vec<&Layer> {
    c.layers.iter().collect()
}

fn nodes(g: &PropGroup) -> Vec<&Node> {
    g.children.iter().collect()
}

/// A list of things with ids (layers, properties), merged one id at a time: in the order they
/// have now, then the ones the preview removed put back where they were.
fn ordered<T: Clone, K: PartialEq + Copy>(
    before: &[&T],
    after: &[&T],
    now: &[&T],
    id: impl Fn(&T) -> K,
    merge_one: impl Fn(Option<&T>, Option<&T>, Option<&T>) -> Option<T>,
) -> Vec<T> {
    fn find<'a, T, K: PartialEq>(list: &[&'a T], k: K, id: &impl Fn(&T) -> K) -> Option<&'a T> {
        list.iter().copied().find(|x| id(x) == k)
    }
    let one = |k: K| merge_one(find(before, k, &id), find(after, k, &id), find(now, k, &id));
    let mut merged: Vec<T> = now.iter().filter_map(|x| one(id(x))).collect();
    for (at, x) in before.iter().enumerate() {
        if find(now, id(x), &id).is_none()
            && let Some(back) = one(id(x))
        {
            merged.insert(at.min(merged.len()), back);
        }
    }
    merged
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Dialog;
    use crate::panels::live_preview;
    use effectcraft_engine::Session;
    use effectcraft_engine::project::LayerId;
    use serde_json::json;

    fn app_with_light() -> (EffectcraftApp, u64) {
        let mut s = Session::default();
        s.execute("comp.new", json!({"name": "Scene", "width": 320, "height": 180, "duration": 1})).unwrap();
        let light = s.execute("layer.newLight", json!({"kind": "Point"})).unwrap()["layer"].as_u64().unwrap();
        (EffectcraftApp::new(s), light)
    }

    fn name_of(app: &EffectcraftApp, layer: u64) -> String {
        app.session.active_comp().unwrap().layer(LayerId(layer)).unwrap().name.clone()
    }

    fn layer_count(app: &EffectcraftApp) -> usize {
        app.session.active_comp().unwrap().layers.len()
    }

    /// The preview renames the light; a null is added meanwhile (what a finished background job
    /// would do). Cancel takes the rename back and keeps the null, with one undo step for it.
    #[test]
    fn cancelling_a_preview_keeps_an_edit_made_while_it_was_open() {
        let (mut app, light) = app_with_light();
        let original = name_of(&app, light);
        app.dialog = Some(Dialog::LightSettings);
        live_preview::begin(&mut app, Dialog::LightSettings);
        let rename = |name: &str| json!({"layer": light, "name": name});
        live_preview::sync(&mut app, "layer.rename", rename(&original));
        live_preview::sync(&mut app, "layer.rename", rename("Previewed"));
        assert_eq!(name_of(&app, light), "Previewed");
        let layers = layer_count(&app);
        app.session.execute("layer.newNull", json!({})).unwrap();
        live_preview::cancel(&mut app);
        assert_eq!(name_of(&app, light), original, "the preview is taken back");
        assert_eq!(layer_count(&app), layers + 1, "the other edit stays");
        assert!(app.session.undo());
        assert_eq!(layer_count(&app), layers, "and has its own undo step");
        assert_eq!(name_of(&app, light), original);
    }

    /// With nothing else done meanwhile the checkpoint is restored as before.
    #[test]
    fn cancelling_an_undisturbed_preview_restores_the_checkpoint() {
        let (mut app, light) = app_with_light();
        let original = name_of(&app, light);
        let steps = app.session.history.undo.len();
        app.dialog = Some(Dialog::LightSettings);
        live_preview::begin(&mut app, Dialog::LightSettings);
        live_preview::sync(&mut app, "layer.rename", json!({"layer": light, "name": original}));
        live_preview::sync(&mut app, "layer.rename", json!({"layer": light, "name": "Previewed"}));
        live_preview::cancel(&mut app);
        assert_eq!(name_of(&app, light), original);
        assert_eq!(app.session.history.undo.len(), steps);
    }

    /// An item both the preview and another edit changed keeps the other edit.
    #[test]
    fn a_layer_both_edits_changed_keeps_the_other_edit() {
        let (mut app, light) = app_with_light();
        let original = name_of(&app, light);
        app.dialog = Some(Dialog::LightSettings);
        live_preview::begin(&mut app, Dialog::LightSettings);
        live_preview::sync(&mut app, "layer.rename", json!({"layer": light, "name": original}));
        live_preview::sync(&mut app, "layer.rename", json!({"layer": light, "name": "Previewed"}));
        app.session.execute("layer.rename", json!({"layer": light, "name": "Renamed elsewhere"})).unwrap();
        live_preview::cancel(&mut app);
        assert_eq!(name_of(&app, light), "Renamed elsewhere");
    }

    fn position_of(app: &EffectcraftApp, layer: u64) -> effectcraft_engine::keyframe::Value {
        let l = app.session.active_comp().unwrap().layer(LayerId(layer)).unwrap();
        l.transform().unwrap().get("position").unwrap().value.clone()
    }

    /// The preview and another edit both changed the light, each a different part of it: Cancel
    /// takes back the preview's part and keeps the other.
    #[test]
    fn a_layer_both_edits_changed_keeps_the_other_edit_and_loses_the_preview() {
        let (mut app, light) = app_with_light();
        let original = name_of(&app, light);
        app.dialog = Some(Dialog::LightSettings);
        live_preview::begin(&mut app, Dialog::LightSettings);
        live_preview::sync(&mut app, "layer.rename", json!({"layer": light, "name": original}));
        live_preview::sync(&mut app, "layer.rename", json!({"layer": light, "name": "Previewed"}));
        app.session.execute("layer.setTransform", json!({"layers": [light], "prop": "position", "value": [12, 34, 56]})).unwrap();
        let moved = position_of(&app, light);
        live_preview::cancel(&mut app);
        assert_eq!(name_of(&app, light), original, "the preview's rename is taken back");
        assert_eq!(position_of(&app, light), moved, "the other edit stays");
    }

    /// An Undo took the preview out already: Cancel changes nothing, and Redo still has it.
    #[test]
    fn cancelling_a_preview_that_was_undone_changes_nothing() {
        let (mut app, light) = app_with_light();
        let original = name_of(&app, light);
        app.dialog = Some(Dialog::LightSettings);
        live_preview::begin(&mut app, Dialog::LightSettings);
        live_preview::sync(&mut app, "layer.rename", json!({"layer": light, "name": original}));
        live_preview::sync(&mut app, "layer.rename", json!({"layer": light, "name": "Previewed"}));
        assert!(app.session.undo());
        let (undo, redo) = (app.session.history.undo.len(), app.session.history.redo.len());
        live_preview::cancel(&mut app);
        assert_eq!(name_of(&app, light), original);
        assert_eq!((app.session.history.undo.len(), app.session.history.redo.len()), (undo, redo));
    }

    /// The preview is applied again on top of an edit made under it, so a later Cancel restores
    /// exactly the project before the preview, other edit included.
    #[test]
    fn a_sync_after_another_edit_puts_the_preview_back_on_top() {
        let (mut app, light) = app_with_light();
        let original = name_of(&app, light);
        app.dialog = Some(Dialog::LightSettings);
        live_preview::begin(&mut app, Dialog::LightSettings);
        let rename = json!({"layer": light, "name": "Previewed"});
        live_preview::sync(&mut app, "layer.rename", json!({"layer": light, "name": original}));
        live_preview::sync(&mut app, "layer.rename", rename.clone());
        let steps = app.session.history.undo.len();
        app.session.execute("layer.setTransform", json!({"layers": [light], "prop": "position", "value": [12, 34, 56]})).unwrap();
        let moved = position_of(&app, light);
        live_preview::sync(&mut app, "layer.rename", rename);
        assert_eq!((name_of(&app, light), position_of(&app, light)), ("Previewed".to_string(), moved.clone()));
        assert_eq!(app.session.history.undo.len(), steps + 1);
        assert!(app.session.undo());
        assert_eq!((name_of(&app, light), position_of(&app, light)), (original.clone(), moved.clone()), "the preview is the newest step");
        assert!(app.session.redo());
        live_preview::cancel(&mut app);
        assert_eq!((name_of(&app, light), position_of(&app, light)), (original, moved));
    }
}
