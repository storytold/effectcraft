use super::{Comp, CompSelection, EngineError, Event, ItemId, LayerId, ParkedEditor, Result, Session, Tick, Value, commands};

/// `t` as a current time of `comp`: a frame within its duration, up to its last
/// ([`Comp::last_frame_time`]), so a final partial frame stays reachable.
fn comp_frame_at(comp: &Comp, t: Tick) -> Tick {
    comp.frame_rate.snap_nearest(t.max(Tick::ZERO)).min(comp.last_frame_time())
}

fn mask_exists(project: &crate::Project, comp: ItemId, layer: LayerId, mask: crate::Uid) -> bool {
    project.comp(comp).and_then(|c| c.layer(layer)).and_then(|l| l.masks()).is_some_and(|m| m.groups().any(|g| g.uid == mask))
}

fn has_tracker(comp: &Comp, layer: LayerId, tracker: crate::Uid) -> bool {
    comp.layer(layer).is_some_and(|l| l.tracker(tracker).is_some())
}

/// The comp a background job works in. The job can end after an undo, when the number of its comp
/// may be that of a new one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct JobComp {
    pub(crate) id: ItemId,
    identity: Option<u64>,
}

impl Session {
    /// Keep selections valid after the project was replaced by another state (undo, redo, a
    /// history jump, a rollback): the same layer id can name a different document, so the
    /// on-canvas editor gets a fresh IME epoch only when its own document changed.
    ///
    /// Normally `before` is [`commands::text_edit::active_editor_snapshot`] taken from the
    /// state this call is about to replace. Atomic batch rollback is the exception: it has
    /// already restored the pre-batch state and passes the snapshot of the failing intermediate
    /// state, so a transient restart or component switch inside the batch still rejects reviving
    /// the old composition. A restored state that still has the same composition, layer and
    /// editor session and shows byte/style-equivalent text (an opacity or other property undo)
    /// keeps the editor's owner and selection; a different document, comp, layer or session clamps the
    /// selection and starts a new epoch. A closed editor stays closed, and a fallback comp's
    /// matching layer id never inherits the old comp's session. `None` means no editor was open
    /// when the snapshot was taken; if one is open after the replacement it is treated as an
    /// unverified document replacement, so it never inherits an old composition.
    pub fn sanitize_after_replacement(&mut self, before: Option<&commands::text_edit::EditorSnapshot>) {
        let project = self.project.clone();
        self.retain_mask_targets_in(&project);
        self.retain_camera_picks_in(&project);
        self.sanitize_state();
        commands::text_edit::after_replacement(self, before);
    }

    /// Let go of cameras picked in a 3D View menu that the restored state lacks: undo can rewind
    /// the layer id allocator, and a camera created next with the same id is not the one picked.
    /// The same goes for the camera a locked viewer keeps; the viewer itself stays.
    pub(crate) fn retain_camera_picks_in(&mut self, project: &crate::Project) {
        let is_camera = |comp: ItemId, id: &LayerId| project.comp(comp).and_then(|c| c.layer(*id)).is_some_and(|l| l.is_camera());
        for (cid, views) in &mut self.state.views3d {
            views.cameras.retain(|pos, id| *pos < 4 && is_camera(*cid, id));
        }
        if let Some(lv) = self.state.locked_viewer.as_mut()
            && lv.camera.is_some_and(|id| !is_camera(lv.comp, &id))
        {
            lv.camera = None;
        }
    }

    pub fn track_mask_target(&mut self, comp: ItemId, layer: LayerId, mask: crate::Uid) -> std::sync::Arc<crate::MaskTarget> {
        let target = std::sync::Arc::new(crate::MaskTarget { comp, layer, mask });
        self.mask_target = std::sync::Arc::downgrade(&target);
        target
    }

    pub fn tracks_mask(&self, target: &std::sync::Arc<crate::MaskTarget>) -> bool {
        self.mask_target.ptr_eq(&std::sync::Arc::downgrade(target)) && mask_exists(&self.project, target.comp, target.layer, target.mask)
    }

    /// Drop reveals for removed masks before the restored allocator can reuse their IDs.
    pub(crate) fn retain_mask_targets_in(&mut self, project: &crate::Project) {
        if self.mask_target.upgrade().is_some_and(|t| !mask_exists(project, t.comp, t.layer, t.mask)) {
            self.mask_target = Default::default();
        }
        self.events.retain(|event| {
            let Event::Frontend { command, params } = event else { return true };
            if command != "timeline.revealMask" {
                return true;
            }
            let id = |k: &str| params.get(k).and_then(Value::as_u64);
            matches!((id("comp"), id("layer"), id("mask")), (Some(c), Some(l), Some(m)) if mask_exists(project, ItemId(c), LayerId(l), m))
        });
    }

    /// Drop selections that no longer exist. Each comp keeps its own selection (#1001); a layer id
    /// counts only inside the comp that owns it, so the active comp never sees another comp's layers.
    /// Validate property UIDs too: undo can remove a control and rewind the allocator, so keeping
    /// its selection could silently select a different property when the UID is reused. Group
    /// selections remain valid even though groups are not leaf properties. The 3D views of a comp
    /// that is gone stay, for the undo, redo or history jump that brings it back, also while
    /// another comp has its id (`EditorState::bind_views3d`).
    pub fn sanitize_state(&mut self) {
        let p = self.project.clone();
        self.state.bind_views3d(&p);
        self.state.open_comps.retain(|c| p.comp(*c).is_some());
        self.state.comp_selections.retain(|cid, sel| {
            let Some(c) = p.comp(*cid) else { return false };
            let ids: Vec<LayerId> = c.layers.iter().map(|l| l.id).collect();
            sel.layers.retain(|l| ids.contains(l));
            sel.props.retain(|(lid, uid)| c.layer(*lid).is_some_and(|l| l.props.find(*uid).is_some() || l.props.find_group(*uid).is_some()));
            sel.keys.retain(|k| c.layer(k.layer).is_some_and(|l| l.props.find(k.prop).is_some()));
            sel.vertices.retain(|v| ids.contains(&v.layer));
            sel.current_track = sel.current_track.filter(|(l, t)| has_tracker(c, *l, *t));
            !sel.is_empty()
        });
        if self.state.active_comp.is_some_and(|c| p.comp(c).is_none()) {
            self.clear_live_selection();
            // A matching layer id in the fallback comp is not the document being edited.
            self.state.text_edit = None;
            self.state.active_comp = self.state.open_comps.first().copied();
            if let Some(id) = self.state.active_comp {
                self.recall_selection(id);
            }
        }
        if let Some(c) = self.state.active_comp.and_then(|cid| p.comp(cid)) {
            let ids: Vec<LayerId> = c.layers.iter().map(|l| l.id).collect();
            self.state.selected_layers.retain(|l| ids.contains(l));
            self.state.selected_props.retain(|(lid, uid)| c.layer(*lid).is_some_and(|l| l.props.find(*uid).is_some() || l.props.find_group(*uid).is_some()));
            self.state.selected_keys.retain(|k| c.layer(k.layer).is_some_and(|l| l.props.find(k.prop).is_some()));
            self.state.selected_vertices.retain(|v| ids.contains(&v.layer));
        }
        self.state.current_track = self.state.current_track.filter(|(l, t)| self.active_comp().is_some_and(|c| has_tracker(c, *l, *t)));
        self.state.project_selection.retain(|i| p.item(*i).is_some());
        commands::text_edit::sanitize(self);
    }

    /// Put back editor state kept apart from its project (the web app's last-session snapshot
    /// stores the two separately), over the project this session holds. The comp identities that
    /// tell a reused id from a comp that returns are not kept with it, and the history that could
    /// bring back a comp that is gone is not either, so the 3D views of ids that name no comp are
    /// dropped: a comp made later with such an id starts at the default views.
    pub fn restore_editor_state(&mut self, mut state: crate::EditorState) {
        state.views3d.retain(|id, _| self.project.comp(*id).is_some());
        self.state = state;
        self.state.bind_views3d(&self.project);
    }

    pub fn active_comp(&self) -> Option<&Comp> {
        self.project.comp(self.state.active_comp?)
    }

    /// [`Session::active_comp`] as a shared snapshot (an `Arc` clone, not a deep copy).
    pub fn active_comp_arc(&self) -> Option<std::sync::Arc<Comp>> {
        self.project.comp_arc(self.state.active_comp?)
    }

    pub fn active_comp_id(&self) -> Option<ItemId> {
        self.state.active_comp.filter(|c| self.project.comp(*c).is_some())
    }

    /// Current time of a comp.
    pub fn time_of(&self, comp: ItemId) -> Tick {
        self.state.times.get(&comp).copied().unwrap_or(Tick::ZERO)
    }

    /// Current time of the active comp.
    pub fn time(&self) -> Tick {
        self.state.active_comp.and_then(|c| self.state.times.get(&c).copied()).unwrap_or(Tick::ZERO)
    }

    /// Move the active comp's current time.
    ///
    /// Time is an external boundary for the on-canvas text editor too: an animated Source Text
    /// can show a different document at another time. The document is snapshotted only while an
    /// editor is open, so playback with no text editor does no text copying.
    pub fn set_time(&mut self, t: Tick) {
        if let Some(c) = self.state.active_comp {
            self.set_time_of(c, t);
        }
    }

    /// Move `comp`'s current time, as [`Session::set_time`] does for the active comp.
    pub fn set_time_of(&mut self, c: ItemId, t: Tick) {
        let t = self.project.comp(c).map_or(t, |comp| comp_frame_at(comp, t));
        let edited = commands::text_edit::active_editor_snapshot(self);
        self.state.times.insert(c, t);
        if self.prefs.general.sync_time_related_items {
            // Direct call: this `set_time_of` owns the editor snapshot for both time changes,
            // so a synced move does not take a second snapshot or start a second epoch.
            self.sync_related_times_inner(c, t);
        }
        commands::text_edit::after_external_change(self, edited.as_ref());
    }

    /// Settings ▸ General ▸ Synchronize Time of All Related Items: moving the current time of
    /// `comp` moves the current time of the comps nested in it (through their precomp layers'
    /// timing) and of the comps it is nested in, so every related viewer shows the same moment.
    pub fn sync_related_times(&mut self, comp: ItemId, t: Tick) {
        // Moving a related comp can move the active one, so the editor's document is checked
        // here too; the snapshot is skipped entirely when no text editor is open.
        let edited = commands::text_edit::active_editor_snapshot(self);
        self.sync_related_times_inner(comp, t);
        commands::text_edit::after_external_change(self, edited.as_ref());
    }

    /// Sets the time of every comp related to `comp` through precomp layers: down into the comps
    /// it nests (through each layer's timing) and up into the comps nesting it. A seen-set keeps
    /// cycles and diamonds finite; each found time goes through [`comp_frame_at`] (as a direct move
    /// does) and is stored in `state.times`. The caller owns the text-editor boundary.
    fn sync_related_times_inner(&mut self, comp: ItemId, t: Tick) {
        let mut seen = std::collections::BTreeSet::from([comp]);
        let mut todo = vec![(comp, t)];
        let mut found = vec![];
        while let Some((cid, ct)) = todo.pop() {
            if cid != comp {
                found.push((cid, ct));
            }
            let Some(c) = self.project.comp(cid) else { continue };
            // Down: the comps this one nests.
            for l in &c.layers {
                if let effectcraft_project::LayerSource::Comp { item } = &l.source
                    && seen.insert(*item)
                {
                    todo.push((*item, l.layer_time(ct)));
                }
            }
            // Up: the comps nesting this one.
            for iid in self.project.items.keys() {
                if let Some(pc) = self.project.comp(*iid)
                    && let Some(l) = pc.layers.iter().find(|l| matches!(&l.source, effectcraft_project::LayerSource::Comp { item } if *item == cid))
                    && seen.insert(*iid)
                {
                    todo.push((*iid, l.comp_time(ct)));
                }
            }
        }
        for (cid, ct) in found {
            if let Some(c) = self.project.comp(cid) {
                let ct = comp_frame_at(c, ct);
                self.state.times.insert(cid, ct);
            }
        }
    }

    /// Make `id` the active comp, parking the previous comp's selection and restoring this one's.
    /// A text-edit session belongs to the comp that owned it, so opening another comp ends it; even
    /// a same-numbered layer in the new comp must not inherit the old IME composition.
    pub fn activate_comp(&mut self, id: ItemId) {
        if self.project.comp(id).is_none() || self.state.active_comp == Some(id) {
            return;
        }
        self.switch_selection(Some(id));
    }

    /// Leave no comp active, keeping the one that was active in [`EditorState::comp_selections`].
    pub fn activate_comp_none(&mut self) {
        self.switch_selection(None);
    }

    /// Make comp `id` the active one while a command runs in it, until [`Session::end_visit`].
    pub(crate) fn visit_comp(&mut self, id: ItemId) {
        self.state.visits.push(self.state.active_comp);
        self.switch_selection(Some(id));
        self.sanitize_state();
    }

    /// Make the comp active again that was before [`Session::visit_comp`]. Nothing to do when the
    /// command opened a comp: that one stays active.
    pub(crate) fn end_visit(&mut self) {
        let Some(&from) = self.state.visits.last() else { return };
        self.switch_selection(from);
        // The command can have changed or removed what this comp had selected or was editing.
        self.sanitize_state();
        self.state.visits.pop();
    }

    /// The comp `id`, for a background job that works in it.
    pub(crate) fn job_comp(&self, id: ItemId) -> JobComp {
        JobComp { id, identity: self.project.comp_ids.get(id) }
    }

    /// Whether the project still has the comp a job was started in.
    pub(crate) fn has_job_comp(&self, comp: JobComp) -> bool {
        self.project.comp(comp.id).is_some() && self.job_comp(comp.id) == comp
    }

    /// Put the result of a background job into its comp, whichever is active by then.
    pub(crate) fn in_job_comp<T>(&mut self, comp: JobComp, f: impl FnOnce(&mut Session) -> Result<T>) -> Result<T> {
        if !self.has_job_comp(comp) {
            return Err(EngineError::Other("its composition is no longer in the project".into()));
        }
        self.in_comp(comp.id, f)
    }

    /// Run `f` with comp `id` active: a command that names it, or the result of a job that was
    /// started in it and ends when another comp is active.
    pub(crate) fn in_comp<T>(&mut self, id: ItemId, f: impl FnOnce(&mut Session) -> T) -> T {
        if self.state.active_comp == Some(id) || self.project.comp(id).is_none() {
            return f(self);
        }
        self.visit_comp(id);
        // The caller may catch a panic and go on with this session.
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(self)));
        self.end_visit();
        r.unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    }

    /// The comp a person sees: the active one, except while a command runs in another.
    pub(crate) fn seen_comp(&self) -> Option<ItemId> {
        self.state.visits.first().copied().unwrap_or(self.state.active_comp)
    }

    /// The layers selected in `comp`, whether or not it is the active one.
    pub fn selected_layers_in(&self, comp: ItemId) -> &[LayerId] {
        if self.state.active_comp == Some(comp) {
            return &self.state.selected_layers;
        }
        self.state.comp_selections.get(&comp).map_or(&[], |sel| &sel.layers)
    }

    /// End every visit, for what opens or closes a comp: that starts from the comp a person sees.
    pub(crate) fn end_visits(&mut self) {
        while !self.state.visits.is_empty() {
            self.end_visit();
        }
    }

    /// Make `comp` the active one: the live selection is kept for the comp that was active, and the
    /// one kept for `comp` becomes the live one.
    fn switch_selection(&mut self, comp: Option<ItemId>) {
        self.remember_selection();
        self.state.active_comp = comp;
        match comp {
            Some(id) => self.recall_selection(id),
            None => self.clear_live_selection(),
        }
    }

    fn remember_selection(&mut self) {
        // Only the comp a person sees has a text editor, and it stays open during a visit.
        let edited = commands::text_edit::active_editor_snapshot(self);
        let text_edit = self.state.text_edit.take();
        if !self.state.visits.is_empty() && self.state.active_comp == self.seen_comp() {
            self.state.parked_editor = text_edit.map(|text_edit| ParkedEditor { text_edit, edited });
        }
        let Some(id) = self.state.active_comp else { return };
        let sel = CompSelection {
            layers: self.state.selected_layers.clone(),
            props: self.state.selected_props.clone(),
            keys: self.state.selected_keys.clone(),
            vertices: self.state.selected_vertices.clone(),
            // Opening another comp ends the current track of the one it leaves.
            current_track: self.state.current_track.filter(|_| !self.state.visits.is_empty()),
        };
        if sel.is_empty() {
            self.state.comp_selections.remove(&id);
        } else {
            self.state.comp_selections.insert(id, sel);
        }
    }

    fn recall_selection(&mut self, id: ItemId) {
        match self.state.comp_selections.remove(&id) {
            Some(sel) => {
                self.state.selected_layers = sel.layers;
                self.state.selected_props = sel.props;
                self.state.selected_keys = sel.keys;
                self.state.selected_vertices = sel.vertices;
                self.state.current_track = sel.current_track;
            }
            None => self.clear_live_selection(),
        }
        if self.seen_comp() == Some(id)
            && let Some(editor) = self.state.parked_editor.take()
        {
            self.state.text_edit = Some(editor.text_edit);
            commands::text_edit::after_external_change(self, editor.edited.as_ref());
        }
    }

    fn clear_live_selection(&mut self) {
        self.state.selected_layers.clear();
        self.state.selected_props.clear();
        self.state.selected_keys.clear();
        self.state.selected_vertices.clear();
        self.state.current_track = None;
    }

    /// Open a comp in the viewer/timeline and make it active.
    pub fn open_comp(&mut self, id: ItemId) {
        if self.project.comp(id).is_none() {
            return;
        }
        self.end_visits();
        if !self.state.open_comps.contains(&id) {
            self.state.open_comps.push(id);
        }
        if self.state.active_comp != Some(id) {
            let previous = self.state.active_comp;
            self.state.recent_comps.retain(|c| *c != id && Some(*c) != previous);
            if let Some(previous) = previous {
                self.state.recent_comps.insert(0, previous);
                self.state.recent_comps.truncate(32);
            }
        }
        self.activate_comp(id);
        self.events.push(Event::OpenComp(id));
    }

    /// The open compositions, their current times and their 3D views, as a project file records
    /// them ([`effectcraft_project::SavedView`]).
    pub fn saved_view(&self) -> effectcraft_project::SavedView {
        let comp_times = self.state.times.iter().filter(|(id, _)| self.project.comp(**id).is_some()).map(|(id, t)| (*id, *t)).collect();
        // Each comp's 3D views (the view of every view of the layout, the moved view cameras).
        // Comps still at the default views are left out, and so is a comp whose views would not
        // read back (a view camera holding a number JSON can't store).
        let views3d = self
            .state
            .views3d
            .iter()
            .filter(|(id, v)| self.project.comp(**id).is_some() && **v != effectcraft_render::three_d::Views3D::default())
            .filter_map(|(id, v)| {
                let value = serde_json::to_value(v).ok()?;
                serde_json::from_value::<effectcraft_render::three_d::Views3D>(value.clone()).ok().filter(|back| back == v)?;
                Some((*id, value))
            })
            .collect();
        effectcraft_project::SavedView {
            active_comp: self.seen_comp(),
            open_comps: self.state.open_comps.clone(),
            comp_times,
            views3d,
            view_layout: Some(self.state.view_layout).filter(|n| matches!(n, 2 | 4)),
        }
    }

    /// Reopen the compositions a project file was saved with (#748), each at its saved current
    /// time (#1714) and with its saved 3D views and view layout. Ids that no longer name a comp
    /// are skipped, and so are 3D views that don't read. A view camera with a coordinate
    /// past 1e10, a perspective zoom past 1e6 or an orthographic scale past 3e4 is brought to the limit
    /// ([`effectcraft_render::three_d::ViewCam::limited`], which the commands that write view
    /// cameras apply too, so a session's cameras come back as they were saved), as values past
    /// the limits are corrected on opening (#788). One that can't be drawn at all (a zoom of 0 or
    /// less, a number that isn't finite) is dropped, so that view opens at its default camera.
    /// A list of extra panes is cut to the ones a session can set (`Views3D::DEFAULT_PANES`). With no comp left the project
    /// stays on the comp [`Session::replace_project`] opened (its first), as files from before the
    /// view was saved do. Returns what it corrected or dropped among the view cameras, one line
    /// each, for `file.open` to list with the other corrections (`repaired`).
    pub fn restore_view(&mut self, view: &effectcraft_project::SavedView) -> Vec<String> {
        use effectcraft_render::three_d::Views3D;
        let mut corrected = Vec::new();
        for (id, value) in &view.views3d {
            if self.project.comp(*id).is_some()
                && let Ok(mut views) = serde_json::from_value::<Views3D>(value.clone())
            {
                let name = self.project.item(*id).map(|item| item.name.clone()).unwrap_or_default();
                views.panes.truncate(Views3D::DEFAULT_PANES.len());
                views.cams.retain(|v, cam| match cam.limited() {
                    Some(limited) => {
                        if limited != *cam {
                            corrected.push(format!("{name}: the camera of 3D view {} was brought within the limits of a view camera", v.label()));
                            *cam = limited;
                        }
                        true
                    }
                    None => {
                        corrected.push(format!("{name}: the camera of 3D view {} can't be drawn, so that view opens at its default camera", v.label()));
                        false
                    }
                });
                self.state.views3d.insert(*id, views);
            }
        }
        if let Some(n) = view.view_layout {
            self.state.view_layout = n;
        }
        for (id, t) in &view.comp_times {
            if let Some(comp) = self.project.comp(*id) {
                let t = comp_frame_at(comp, *t);
                self.state.times.insert(*id, t);
            }
        }
        let mut open: Vec<ItemId> = Vec::new();
        for id in view.open_comps.iter().copied().filter(|id| self.project.comp(*id).is_some()) {
            if !open.contains(&id) {
                open.push(id);
            }
        }
        let Some(active) = view.active_comp.filter(|id| self.project.comp(*id).is_some()).or_else(|| open.first().copied()) else { return corrected };
        self.state.open_comps = open;
        self.open_comp(active);
        corrected
    }

    /// The 3D view camera of a comp's viewer (None = the active camera). A picked camera layer is
    /// evaluated at the comp's playhead time.
    pub fn view_camera(&self, comp: ItemId) -> Option<effectcraft_render::three_d::CameraState> {
        let c = self.project.comp(comp)?;
        if !c.has_3d() {
            return None;
        }
        let views = self.state.views3d.get(&comp)?;
        let t = self.time_of(comp);
        // A camera layer picked by name looks through that layer; the active camera needs no override.
        if let Some(layer) = views.through_camera(c, t, views.active()).filter(|l| c.active_camera(t).map(|a| a.id) != Some(l.id)) {
            let ctx = effectcraft_render::EvalCtx {
                project: &self.project,
                comp_id: comp,
                comp: c,
                time: t,
                expr: self.expr.as_deref(),
                footage: None,
                property_overrides: &[],
                media_overrides: &[],
                reads: None,
            };
            return Some(effectcraft_render::three_d::camera::layer_camera(&ctx, layer));
        }
        views.override_camera(c.width as f64, c.height as f64)
    }

    /// The 3D view override of a comp's viewer that does not depend on time: a custom view's
    /// camera (None = the comp's own camera, or a picked camera layer: see
    /// [`Session::view_camera_layer`]).
    pub fn view_override(&self, comp: ItemId) -> Option<effectcraft_render::three_d::CameraState> {
        let c = self.project.comp(comp)?;
        if !c.has_3d() {
            return None;
        }
        self.state.views3d.get(&comp)?.override_camera(c.width as f64, c.height as f64)
    }

    /// The camera layer the main view of a comp's viewer looks through when it was picked by name
    /// in the 3D View menu. It is evaluated at each frame's own time by the renderer
    /// ([`effectcraft_render::RenderOpts::camera`]), so frames of other times use the camera as
    /// it is then.
    pub fn view_camera_layer(&self, comp: ItemId) -> Option<effectcraft_project::LayerId> {
        let c = self.project.comp(comp)?;
        if !c.has_3d() {
            return None;
        }
        let views = self.state.views3d.get(&comp)?;
        let active = views.active();
        if views.view_at(active) != effectcraft_render::three_d::View3D::ActiveCamera {
            return None;
        }
        views.picked_camera(c, active).map(|l| l.id)
    }

    /// Resolve a comp reference (item id number or name; `None`/null = the active comp).
    pub fn resolve_comp(&self, comp: Option<&Value>) -> Result<ItemId> {
        let p = match comp {
            Some(v) if !v.is_null() => serde_json::json!({ "comp": v }),
            _ => serde_json::json!({}),
        };
        commands::comp_id(self, &p)
    }
}
