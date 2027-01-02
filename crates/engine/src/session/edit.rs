use std::collections::HashSet;

use effectcraft_project::render_queue::{OutputState, RenderStatus};

use crate::render_queue::{end_active_outputs, same_setup};

use super::{Arc, EditorState, EngineError, Event, ItemId, Project, Result, Session, camera_track, commands, roto, warp};

impl Session {
    /// Apply an undoable edit. `merge`: consecutive edits with the same key fold into one step.
    ///
    /// Every edit is an external boundary for the on-canvas text editor: if it replaced the
    /// document the editor is showing, the selection is clamped and the editor gets a fresh IME
    /// epoch. The editor's own typing goes through `edit_text_doc`, which owns that
    /// document and must not treat its own keystrokes as a replacement.
    pub fn edit<T>(&mut self, label: &str, merge: Option<&str>, f: impl FnOnce(&mut Project, &mut EditorState) -> Result<T>) -> Result<T> {
        self.edit_once(label, merge, true, f)
    }

    /// [`Session::edit`] for the on-canvas editor's own text changes. Its document is the one
    /// the editor owns, so a change here is typing, not a replacement behind the IME's back.
    pub(crate) fn edit_text_doc<T>(&mut self, label: &str, merge: Option<&str>, f: impl FnOnce(&mut Project, &mut EditorState) -> Result<T>) -> Result<T> {
        self.edit_once(label, merge, false, f)
    }

    fn edit_once<T>(&mut self, label: &str, merge: Option<&str>, external: bool, f: impl FnOnce(&mut Project, &mut EditorState) -> Result<T>) -> Result<T> {
        let mut f = Some(f);
        let mut out = None;
        self.edit_dyn(label, merge, external, &mut |p, st| {
            if let Some(f) = f.take() {
                out = Some(f(p, st)?);
            }
            Ok(())
        })?;
        out.ok_or_else(|| EngineError::Other(String::new()))
    }

    fn edit_dyn(&mut self, label: &str, merge: Option<&str>, external: bool, f: &mut dyn FnMut(&mut Project, &mut EditorState) -> Result<()>) -> Result<()> {
        let edited = if external { commands::text_edit::active_editor_snapshot(self) } else { None };
        self.edit_inner(label, merge, f)?;
        if external {
            commands::text_edit::after_external_change(self, edited.as_ref());
        }
        Ok(())
    }

    /// The shared body of [`Session::edit`] and [`Session::edit_text_doc`].
    ///
    /// Runs `f` on a clone of the project and editor state, then synchronizes derived data (global
    /// light, swatch-linked colours and Essential Graphics), queues invalidated Warp
    /// Stabilizer/camera-tracker work and Roto Brush instances needing re-propagation in the
    /// `*_pending` lists. If the clone has the same content the project and history are left as
    /// they were (only editor-state changes from `f` are kept) and no revision is bumped;
    /// otherwise the previous project is recorded as an undo step under `label`, unless it merges
    /// with the current merge key (then the redo branch is dropped and no step is added, but the
    /// current state gets a new id). An `Err` from `f` propagates with the session unchanged.
    fn edit_inner(&mut self, label: &str, merge: Option<&str>, f: &mut dyn FnMut(&mut Project, &mut EditorState) -> Result<()>) -> Result<()> {
        if self.script_ui.render_host.is_some() {
            return Err(EngineError::Other(crate::scriptui::RENDER_WAIT_MESSAGE.into()));
        }
        let before = self.project.clone();
        let mut p = (*self.project).clone();
        let mut st = self.state.clone();
        f(&mut p, &mut st)?;
        // Layer styles: one Global Light per comp, whichever layer edited it.
        effectcraft_project::styles::sync_global_light(&before, &mut p);
        // Colours linked to swatches take their swatch's colour; a value written while linked
        // unlinks (#3362). Before the Essential Properties below, which copy their source's value,
        // and again after them (only in the comps they changed): a control whose targets they keep
        // equal has written the others. An edit with no swatches before or after does nothing here.
        let swatched = effectcraft_project::swatches::sync_edit(&before, &mut p);
        // Essential Properties of precomp layers follow their comps' Essential Graphics.
        effectcraft_project::essential::sync_project(&before, &mut p);
        if let Some(swatched) = swatched {
            swatched.resync(&mut p);
        }
        // Every template instance has an identity, so a caller can tell when its instance is gone.
        effectcraft_project::essential::assign_instance_ids(&mut p);
        // A comp this edit made is a new comp, also when undo rewound the ids and it got the id of
        // a comp that is gone.
        effectcraft_project::assign_comp_ids(Some(&before), &mut p);
        // Warp Stabilizer analyses made from other frames are cleared (and queued again).
        for w in warp::invalidate(&before, &mut p) {
            if !self.warp_pending.contains(&w) {
                self.warp_pending.push(w);
            }
        }
        // So are 3D Camera Tracker tracks (and solves made with other settings).
        for w in camera_track::invalidate(&before, &mut p) {
            if !self.camera_pending.contains(&w) {
                self.camera_pending.push(w);
            }
        }
        // Roto Brush Input Keys follow the frames; edited instances propagate again.
        for r in roto::sync(&before, &mut p) {
            if !self.roto_pending.contains(&r) {
                self.roto_pending.push(r);
            }
        }
        // Nothing changed (a value set to what it already was): no undo step, not modified.
        if p.same_content(&before) {
            self.state = st;
            return Ok(());
        }
        let same = merge.is_some() && merge.map(str::to_string) == self.history.merge_key;
        if !same {
            // Undone steps aren't lost: they stay in the History panel as a branch.
            let levels = self.prefs.general.undo_levels.max(1) as usize;
            self.history.record(label, before, levels);
        } else {
            self.history.abandon_redo(&before);
            // The edit folds into the previous step: no new undo step, but the project is a
            // different state now, so an id read before it must not pass `expect` any more.
            self.history.renew_current();
        }
        self.history.merge_key = merge.map(str::to_string);
        // A new comp starts at the default 3D views; the views of the comp that had its id are
        // set aside for when the history brings that comp back.
        st.bind_views3d(&p);
        st.release_views3d(&self.history, &p);
        self.project = Arc::new(p);
        self.state = st;
        self.bump();
        Ok(())
    }

    /// Note a change to the on-canvas editor's committed text or session.
    ///
    /// Frontends compare this with [`commands::text_edit::ime_stamp_revision`]; an unrelated
    /// project change must not advance it.
    pub(crate) fn note_text_edit_change(&mut self) {
        // Checked process-wide allocation: a stamp is never wrapped or reused. On exhaustion
        // keep the previous value; an unavailable before/after pair then compares equal and
        // earns no receipt instead of accepting a stale revision.
        if let Some(revision) = commands::text_edit::next_ime_revision() {
            self.ime_revision = self.ime_revision.max(revision);
        }
    }

    pub fn bump(&mut self) {
        self.revision += 1;
        // A Cryptomatte probe is keyed by the revision: an older one never answers again.
        self.drop_crypto_probe();
        // Back at the saved state (undo, redo, a history jump or a rolled-back batch).
        if self.history.same_state(&self.project, &self.saved_project) {
            self.saved_revision = self.revision;
        }
        self.refresh_aux_footage();
        self.events.push(Event::ProjectChanged { revision: self.revision });
    }

    /// Set a comp's Resolution. As in After Effects it is saved with the project (which becomes
    /// modified) but is no undo step, and it changes no pixels: the comp's cached frames stay
    /// valid ([`effectcraft_project::Comp::same_pixels`]).
    pub fn set_resolution(&mut self, comp: ItemId, r: effectcraft_project::Resolution) -> Result<()> {
        if self.script_ui.render_host.is_some() {
            return Err(EngineError::Other(crate::scriptui::RENDER_WAIT_MESSAGE.into()));
        }
        if self.project.comp(comp).ok_or(EngineError::NoComp)?.resolution == r {
            return Ok(());
        }
        self.edit_without_undo(|p| -> Result<()> {
            p.comp_mut(comp).ok_or(EngineError::NoComp)?.resolution = r;
            Ok(())
        })?;
        self.bump();
        Ok(())
    }

    /// Keep what lives outside the undo history after undo, redo or a history jump restored
    /// another state: each comp's Resolution as it is in `from`, the project before that, and how
    /// each queue item's render ended.
    pub(crate) fn keep_view_settings(&mut self, from: &Project) {
        self.keep_render_results();
        let keep: Vec<(ItemId, effectcraft_project::Resolution)> =
            self.project.comps().filter_map(|(id, c)| from.comp(*id).map(|f| (*id, f.resolution)).filter(|(_, r)| *r != c.resolution)).collect();
        if keep.is_empty() {
            return;
        }
        self.edit_without_undo(|p| {
            for (id, r) in keep {
                if let Some(c) = p.comp_mut(id) {
                    c.resolution = r;
                }
            }
        });
    }

    /// The restored state can hold a queue item from before a render of it ended. The item takes
    /// the last result if that render finished (Done), the state is older than it and has the
    /// settings and outputs that were rendered: a state made afterwards, such as one with the item
    /// ticked again, keeps its own. A failed, stopped or refused render is not put over an older
    /// state, so Render takes the item as it did there. An item of the running render is left to
    /// that render. Any other item restored as Rendering takes the last result of its own settings
    /// and outputs, whatever it is, or becomes User Stopped when there is none: nothing else would
    /// end it.
    fn keep_render_results(&mut self) {
        let state = self.history.current_id;
        let mut changed = std::collections::HashMap::new();
        // A project can hold two items with one id. A render updates the first, so only that one
        // takes a result.
        let mut seen = HashSet::new();
        for item in &self.project.render_queue {
            if !seen.insert(item.id) || self.render_pending.contains_key(&item.id) {
                continue;
            }
            let rendering = item.status == RenderStatus::Rendering;
            let mut new = item.clone();
            let found = self.render_results.get(&item.id).and_then(|results| {
                if rendering {
                    results.iter().find(|(_, r)| same_setup(r, item))
                } else {
                    results.last().filter(|(end, r)| state < *end && r.status == RenderStatus::Done && same_setup(r, item))
                }
            });
            match found {
                Some((_, r)) => {
                    new.status = r.status.clone();
                    if r.status == RenderStatus::Done {
                        new.render = false;
                    }
                    new.started = r.started;
                    new.render_time = r.render_time;
                    new.last_output = r.last_output.clone();
                    new.last_timing = r.last_timing.clone();
                    new.last_outputs = r.last_outputs.clone();
                }
                None if rendering => {
                    new.status = RenderStatus::UserStopped;
                    end_active_outputs(&mut new, &OutputState::UserStopped);
                }
                None => continue,
            }
            if new != *item {
                changed.insert(new.id, new);
            }
        }
        if changed.is_empty() {
            return;
        }
        self.edit_without_undo(|p| {
            for item in &mut p.render_queue {
                // `remove` gives it to the first item with the id.
                if let Some(new) = changed.remove(&item.id) {
                    *item = new;
                }
            }
        });
    }

    /// Keep a fork attached across copy-on-write without equating the edit to a saved snapshot.
    pub(crate) fn edit_without_undo<T>(&mut self, edit: impl FnOnce(&mut Project) -> T) -> T {
        let fork = self.history.branches.iter().find(|b| Arc::ptr_eq(&b.parent, &self.project)).map(|b| b.parent.clone());
        let result = edit(Arc::make_mut(&mut self.project));
        if let Some(before) = fork {
            self.history.retarget_branches(&before, &self.project);
        }
        result
    }

    /// The state `left` was the current one and the state with id `id` is now: the history holds
    /// `left` under the id it had, and `id` is the current state's id.
    fn swap_current_state(&mut self, left: &Arc<Project>, id: u64) {
        let left_id = std::mem::replace(&mut self.history.current_id, id);
        self.history.register(left, left_id);
    }

    /// Undoes one step: the current project goes onto the redo stack, per-comp Resolution is kept
    /// as it was, the merge key is cleared, selections are sanitized for the replaced state (the
    /// on-canvas editor gets a new IME epoch only when its own document changed) and the session is
    /// bumped. Returns `false`, changing nothing, when there is nothing to undo.
    pub fn undo(&mut self) -> bool {
        if self.script_ui.render_host.is_some() {
            return false;
        }
        let Some((label, p)) = self.history.undo.pop() else { return false };
        let edited = commands::text_edit::active_editor_snapshot(self);
        let probe = commands::kept_crypto_probe(self);
        let id = self.history.id_of(&p);
        let cur = std::mem::replace(&mut self.project, p);
        self.swap_current_state(&cur, id);
        self.keep_view_settings(&cur);
        self.history.merge_key = None;
        self.sanitize_after_replacement(edited.as_ref());
        self.bump();
        commands::keep_crypto_probe(self, probe, &cur);
        self.history.redo.push((label, cur));
        self.plugin_instances_stale();
        true
    }

    /// Redoes one step: the current project goes back onto the undo stack, per-comp Resolution is
    /// kept, the merge key is cleared, selections are sanitized for the replaced state (a changed
    /// text document starts a new IME epoch) and the session is bumped. Returns `false`, changing
    /// nothing, when there is nothing to redo.
    pub fn redo(&mut self) -> bool {
        if self.script_ui.render_host.is_some() {
            return false;
        }
        let Some((label, p)) = self.history.redo.pop() else { return false };
        let edited = commands::text_edit::active_editor_snapshot(self);
        let probe = commands::kept_crypto_probe(self);
        let id = self.history.id_of(&p);
        let cur = std::mem::replace(&mut self.project, p);
        self.swap_current_state(&cur, id);
        self.keep_view_settings(&cur);
        self.history.merge_key = None;
        self.sanitize_after_replacement(edited.as_ref());
        self.bump();
        commands::keep_crypto_probe(self, probe, &cur);
        self.history.undo.push((label, cur));
        self.plugin_instances_stale();
        true
    }

    /// Bring the open project's instances of plug-in effects up to date with their plug-ins when
    /// effects were registered since the last time ([`upgrade_plugin_effects`]). A project opened
    /// before its helper or plug-in loaded keeps the shape it was saved in, so a parameter the
    /// plug-in gained since is missing from it. As when the project opened, this is no undo step
    /// and leaves a saved project saved.
    pub(crate) fn upgrade_new_plugin_effects(&mut self) {
        let n = crate::effects::plugin::plugin_count();
        if n == self.plugins_seen || self.script_ui.render_host.is_some() {
            return;
        }
        self.plugins_seen = n;
        let Some(p) = upgrade_plugin_effects(&self.project) else { return };
        let was_saved = !self.is_dirty();
        let old = std::mem::replace(&mut self.project, Arc::new(p));
        self.history.preserve_upgraded_state(&old, &self.project);
        if was_saved {
            self.saved_project = self.project.clone();
        }
        self.bump();
    }

    /// The project was replaced by an older state (undo, redo, a history jump, a rolled-back
    /// batch): it may hold plug-in instances in the shape they had before the last upgrade, so the
    /// next command upgrades them again.
    pub(crate) fn plugin_instances_stale(&mut self) {
        self.plugins_seen = usize::MAX;
    }

    pub fn is_dirty(&self) -> bool {
        self.revision != self.saved_revision
    }

    /// The project as it is now is the saved one (after opening or saving it).
    pub fn mark_saved(&mut self) {
        self.saved_project = self.project.clone();
        self.saved_revision = self.revision;
        self.saved_baseline_generation = self.saved_baseline_generation.wrapping_add(1);
    }

    /// The project has changes its file doesn't (a session restored with unsaved changes): it
    /// stays modified until it is saved, whatever is undone.
    pub fn mark_unsaved(&mut self) {
        self.saved_project = Arc::new(Project::default());
        self.saved_baseline_generation = self.saved_baseline_generation.wrapping_add(1);
        self.bump();
    }

    /// Replace the whole project (open/new), resetting history and state.
    pub fn replace_project(&mut self, mut p: Project, path: Option<String>) {
        // Work still running for the closed project stops reading it (see `project_closed`).
        self.project_closed.store(true, std::sync::atomic::Ordering::SeqCst);
        self.project_closed = Arc::default();
        self.mask_target = Default::default();
        if self.stop_render()
            && let Some(mut job) = self.render_job.take()
        {
            // Let the worker notice the cancel; its updates refer to the old project.
            job.wait();
        }
        self.render_job = None;
        self.last_render_item = None;
        self.render_pending.clear();
        self.render_results.clear();
        self.stored_paths = Default::default();
        self.stop_track();
        self.track_job = None;
        self.stop_mask_track();
        self.mask_job = None;
        self.stop_warp();
        self.warp_job = None;
        self.warp_pending.clear();
        self.stop_camera();
        self.camera_job = None;
        self.camera_pending.clear();
        self.stop_roto();
        self.roto_job = None;
        self.roto_pending.clear();
        self.drop_project_tasks();
        self.script_ui.project_epoch = self.script_ui.project_epoch.wrapping_add(1);
        // A saved project can contain a live render snapshot. Its worker and
        // staged files don't belong to the new session. Preserve completed outputs.
        for item in &mut p.render_queue {
            if item.status == RenderStatus::Rendering {
                let reason = "Render interrupted. Queue the item again to restart.".to_owned();
                item.status = RenderStatus::Failed(reason.clone());
                end_active_outputs(item, &OutputState::Failed(reason));
            }
        }
        p.fix_next_id();
        let lost = upgrade_effects(&mut p);
        // The instances of the new project have identities of their own: no caller holds one yet.
        // An in-memory snapshot (a clone of a project in use) may carry identities; drop them so
        // none outlives the replacement.
        p.instance_ids = Default::default();
        effectcraft_project::essential::assign_instance_ids(&mut p);
        effectcraft_project::assign_comp_ids(None, &mut p);
        // Let go of what the closed project's footage and proxies decoded (frames, decoders,
        // models), and of what the new project's files decoded under an earlier project: the
        // media layer keys them by path, and the files may have changed since (#1070).
        for f in super::render::project_footage(&self.project).chain(super::render::project_footage(&p)) {
            super::render::forget_files(self.footage.as_ref(), f);
        }
        self.drop_crypto_probe();
        self.layer_cache.clear();
        // A project an agent opens reads its footage only inside the agent folders; the next one
        // the person opens reads it as before. Reverting the agent's project to its own file (also
        // the reload after it changed on disk) keeps the agent's limits.
        let agents_project_again = self.unconfined_footage.is_some() && self.reverting;
        let own = self.unconfined_footage.take();
        match (self.agent_footage.clone(), own) {
            (Some(wrap), own) => {
                let own = own.unwrap_or_else(|| self.footage.clone());
                self.footage = (wrap.source)(own.clone());
                self.project_recovery = Some(wrap.recovery);
                self.unconfined_footage = Some(own);
            }
            (None, Some(own)) if agents_project_again => self.unconfined_footage = Some(own),
            (None, Some(own)) => {
                self.footage = own;
                self.project_recovery = None;
            }
            (None, None) => {}
        }
        self.project = Arc::new(p);
        // The set of footage effects read the channels of is sent again, even when it is empty.
        self.aux_footage = None;
        self.aux_needs = None;
        self.history.restart();
        let same_project_reload = self.reverting && path.is_some() && self.path == path;
        // Clear inputs now, before another edit can reuse a layer ID discarded by Revert.
        let project = &self.project;
        let mut layer_ids = None;
        self.state.clear_effect_clipboard_layer_references(|id| {
            if !same_project_reload {
                return true;
            }
            let existing = layer_ids.get_or_insert_with(|| project.comps().flat_map(|(_, comp)| comp.layers.iter().map(|l| l.id.0)).collect::<HashSet<_>>());
            !existing.contains(&id)
        });
        // Swatch ids are as local: a copied colour keeps its value and stays linked only to a
        // swatch the reloaded project still has (#3362).
        self.state.clear_effect_clipboard_swatch_links(|id| !same_project_reload || project.swatches.get(id).is_none());
        self.state = EditorState {
            view_layout: 1,
            effect_clipboard: std::mem::take(&mut self.state.effect_clipboard),
            effect_clipboard_cleared_layer_references: self.state.effect_clipboard_cleared_layer_references,
            ..Default::default()
        };
        self.state.bind_views3d(&self.project);
        self.path = path;
        // The stamp is installed by the caller that actually read the file (file.open), from
        // the stamp observed with those bytes. New/demo projects have no file stamp.
        self.project_stamp = None;
        self.project_stamp_unverified = false;
        // (file.open records the file it read, as with the stamp)
        self.project_document = None;
        self.bump();
        self.mark_saved();
        // (channel selection can't be animated, as in After Effects: a document that animated it
        // keeps its first value; said once, not as an error)
        if !lost.is_empty() {
            log::warn!("channel selection is static: keyframes or expressions dropped on {}", lost.join("; "));
            self.toast(format!("Channel selection can't be animated: kept the first value of {}", lost.join(", ")));
        }
        // The viewers' RAM preview shows the closed project's frames, whose comp ids can collide
        // with the new project's.
        self.events.push(Event::PurgeCaches);
        let first = self.project.comps().next().map(|(id, _)| *id);
        if let Some(c) = first {
            self.open_comp(c);
        }
    }
}

/// Bring effect instances saved by earlier versions up to date with the effect registry
/// (renamed / regrouped / added parameters, reordered popups; see
/// [`effectcraft_effects::migrate`]), and a project from before
/// [`effectcraft_project::SCHEMA_EFFECT_SPACE`] into effect space
/// ([`effectcraft_effects::migrate::to_effect_space`]). Shape path operations get the
/// properties added since ([`effectcraft_project::build::upgrade_shape_contents`]). Stamps the
/// current schema. Channel-selection parameters are made static
/// ([`effectcraft_effects::migrate::static_channel_params`]); returns what lost its animation
/// (`Layer: Effect: Parameter`).
#[must_use = "what lost its animation is reported to the user"]
pub fn upgrade_effects(p: &mut Project) -> Vec<String> {
    let mut lost = vec![];
    let to_effect_space = p.schema < effectcraft_project::SCHEMA_EFFECT_SPACE;
    // Schema-1 points used the source domain. Keep that historical origin independent of
    // the current renderer's composition-space policy for effected shapes.
    let mut bounds = std::collections::HashMap::new();
    for (cid, c) in p.comps() {
        for l in &c.layers {
            bounds.insert((*cid, l.id), effectcraft_render::source_effect_bounds(p, c, l));
        }
    }
    let mut next = p.next_id;
    for (cid, it) in p.items.iter_mut() {
        let effectcraft_project::ItemKind::Comp(c) = &mut it.kind else { continue };
        for l in &mut std::sync::Arc::make_mut(c).layers {
            let (size, origin) = bounds.get(&(*cid, l.id)).copied().unwrap_or(([100.0, 100.0], [0.0; 2]));
            // Effect space starts at the bounds' top-left: positions move by minus that corner.
            // Adjustment layers run their effects on the comp below as it is: nothing moves.
            let shift = |o: [f64; 2]| [-o[0], -o[1]];
            let d = if l.switches.adjustment { [0.0; 2] } else { shift(origin) };
            let clone_d = |src: Option<u64>| match src {
                Some(id) => bounds.get(&(*cid, effectcraft_project::LayerId(id))).map_or([0.0; 2], |b| shift(b.1)),
                None => d,
            };
            if let Some(contents) = l.props.sub_mut("contents") {
                effectcraft_project::build::upgrade_shape_contents(&mut effectcraft_project::build::Ids(&mut next), contents);
            }
            let Some(fx) = l.props.sub_mut("effects") else { continue };
            for n in &mut fx.children {
                let effectcraft_project::Node::Group(g) = n else { continue };
                let effectcraft_project::GroupKind::Effect { effect } = &g.kind else { continue };
                if let Some(spec) = effectcraft_effects::find(effect) {
                    effectcraft_effects::migrate::upgrade_instance(spec, g, &mut effectcraft_project::build::Ids(&mut next), size);
                    if to_effect_space {
                        effectcraft_effects::migrate::to_effect_space(spec, g, size, d, &clone_d);
                    }
                    for name in effectcraft_effects::migrate::static_channel_params(spec, g) {
                        lost.push(format!("{}: {}: {name}", l.name, g.name));
                    }
                }
            }
        }
    }
    p.next_id = next;
    p.schema = effectcraft_project::SCHEMA_VERSION;
    lost
}

/// Whether `g` is an instance of a registered plug-in effect (an id that doesn't start with `ec.`).
fn is_plugin_effect(g: &effectcraft_project::PropGroup) -> bool {
    matches!(&g.kind, effectcraft_project::GroupKind::Effect { effect } if !effect.starts_with("ec.") && effectcraft_effects::find(effect).is_some())
}

/// Whether upgrading `g` would change it: it is an instance of a registered plug-in effect that
/// is not up to date with its plug-in. Works on a copy of the one instance, so a project that needs
/// no upgrade is not copied.
fn plugin_instance_outdated(g: &effectcraft_project::PropGroup) -> bool {
    let effectcraft_project::GroupKind::Effect { effect } = &g.kind else { return false };
    if effect.starts_with("ec.") {
        return false;
    }
    let Some(spec) = effectcraft_effects::find(effect) else { return false };
    // The size only gives the value of a point that is added, never whether anything is added.
    let mut next = 0;
    effectcraft_effects::migrate::upgrade_instance(spec, &mut g.clone(), &mut effectcraft_project::build::Ids(&mut next), [100.0, 100.0])
}

/// [`upgrade_effects`] for the instances of plug-in effects only (ids that don't start with
/// `ec.`): parameters their plug-in gained since the project was saved are added with their
/// defaults, and ones it dropped are hidden ([`effectcraft_effects::migrate::upgrade_instance`]).
/// Returns the upgraded project, or `None` when nothing changed.
pub fn upgrade_plugin_effects(project: &Project) -> Option<Project> {
    let p = project;
    // Nothing to upgrade (the usual case after Undo or Redo): leave the comps shared with the
    // history instead of copying them.
    if !p.comps().any(|(_, c)| c.layers.iter().any(|l| l.effects().is_some_and(|fx| fx.groups().any(plugin_instance_outdated)))) {
        return None;
    }
    // Effect bounds of the layers that have such an instance: they size the added point defaults.
    let mut bounds = std::collections::HashMap::new();
    for (cid, c) in p.comps() {
        for l in &c.layers {
            if l.effects().is_some_and(|fx| fx.groups().any(is_plugin_effect)) {
                bounds.insert((*cid, l.id), effectcraft_render::effect_bounds(p, c, l).0);
            }
        }
    }
    if bounds.is_empty() {
        return None;
    }
    let mut p = p.clone();
    let mut changed = false;
    let mut next = p.next_id;
    for (cid, it) in p.items.iter_mut() {
        let effectcraft_project::ItemKind::Comp(c) = &mut it.kind else { continue };
        if !c.layers.iter().any(|l| bounds.contains_key(&(*cid, l.id))) {
            continue;
        }
        for l in &mut std::sync::Arc::make_mut(c).layers {
            let Some(size) = bounds.get(&(*cid, l.id)).copied() else { continue };
            let Some(fx) = l.props.sub_mut("effects") else { continue };
            for n in &mut fx.children {
                let effectcraft_project::Node::Group(g) = n else { continue };
                let effectcraft_project::GroupKind::Effect { effect } = &g.kind else { continue };
                if !effect.starts_with("ec.")
                    && let Some(spec) = effectcraft_effects::find(effect)
                {
                    changed |= effectcraft_effects::migrate::upgrade_instance(spec, g, &mut effectcraft_project::build::Ids(&mut next), size);
                }
            }
        }
    }
    p.next_id = next;
    changed.then_some(p)
}
