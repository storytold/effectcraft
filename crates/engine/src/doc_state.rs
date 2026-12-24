use super::{Deserialize, ItemId, Layer, LayerId, Project, Serialize, Tick, Uid, commands, mask_track, media_browser, roto, viewer};

/// A keyframe reference: layer, property uid, key time (layer time).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct KeyRef {
    pub layer: LayerId,
    pub prop: Uid,
    pub time: Tick,
}

/// A keyframe drag in progress (`keys.move` steps sharing a merge key): the selection it
/// started from and the total offset so far, so every step is applied to the keys as they were
/// before the drag. A key passed over on the way is never overwritten; only the drop position
/// counts, as in After Effects.
#[derive(Clone, Debug)]
pub struct KeyMove {
    pub merge: String,
    pub from: Vec<KeyRef>,
    pub total: Tick,
}

/// Keyframes of one property on the keyframe clipboard.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct KeyClip {
    pub layer: LayerId,
    /// Match-id path relative to the layer (`transform/position`), portable between layers.
    pub path: String,
    /// Keys with times relative to the earliest copied key (layer time).
    pub keys: Vec<effectcraft_keyframe::Keyframe>,
    /// Set by Paste Reversed Keyframes on the mirrored copy it pastes: the keys' sides are already
    /// swapped, and `keys.paste` still has to flip the signs of the ease speeds for the property
    /// each key lands in, which may be of another kind than the source.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub mirrored: bool,
}

/// A selected mask vertex: layer, mask group uid, vertex index.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct VertexRef {
    pub layer: LayerId,
    pub mask: Uid,
    pub index: usize,
}

/// One composition's selection. The active comp's copy lives in [`EditorState::selected_layers`]
/// (and the property, key, and vertex lists); every other comp keeps its own here (#1001).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CompSelection {
    pub layers: Vec<LayerId>,
    pub props: Vec<(LayerId, Uid)>,
    pub keys: Vec<KeyRef>,
    pub vertices: Vec<VertexRef>,
}

impl CompSelection {
    pub(crate) fn is_empty(&self) -> bool {
        self.layers.is_empty() && self.props.is_empty() && self.keys.is_empty() && self.vertices.is_empty()
    }
}

/// Editing state that commands depend on (headless-relevant, serde for agents).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct EditorState {
    pub active_comp: Option<ItemId>,
    /// Open compositions (viewer/timeline tabs), in tab order.
    pub open_comps: Vec<ItemId>,
    /// Compositions that were active before the current one, most recent first (Shift+Esc).
    #[serde(default)]
    pub recent_comps: Vec<ItemId>,
    /// Current time per comp (the CTI).
    pub times: std::collections::BTreeMap<ItemId, Tick>,
    /// Layer selection of the active comp. Other comps' selections are in [`Self::comp_selections`].
    pub selected_layers: Vec<LayerId>,
    /// Selections of comps that are not active, keyed by comp id (#1001).
    #[serde(default)]
    pub comp_selections: std::collections::BTreeMap<ItemId, CompSelection>,
    /// Selected properties / groups (by uid) of selected layers.
    pub selected_props: Vec<(LayerId, Uid)>,
    pub selected_keys: Vec<KeyRef>,
    pub project_selection: Vec<ItemId>,
    /// Layer clipboard (serialized layers) and keyframe clipboard.
    #[serde(skip)]
    pub clipboard: Vec<Layer>,
    /// Copied keyframes (times relative to the earliest copied key).
    #[serde(skip)]
    pub key_clipboard: Vec<KeyClip>,
    /// The last copy was keyframes (Paste pastes keys at the CTI).
    #[serde(skip)]
    pub clip_is_keys: bool,
    /// Values of selected unanimated properties (match path, value), copied with Edit ▸ Copy;
    /// Paste sets the same properties of the selected layers.
    #[serde(skip)]
    pub value_clipboard: Vec<(String, effectcraft_keyframe::Value)>,
    /// The copied keyframes and values as After Effects keyframe text (one layer's Transform
    /// properties), for the system clipboard.
    #[serde(skip)]
    pub keyframe_text: Option<String>,
    /// Copied effect instances, with comp-time key offsets from the earliest copied key.
    /// Paste adds them to the selected layers at the destination comp's CTI.
    #[serde(skip)]
    pub effect_clipboard: Vec<effectcraft_project::PropGroup>,
    /// Layer inputs removed from copied effects as their project changed or reloaded.
    #[serde(skip)]
    pub effect_clipboard_cleared_layer_references: usize,
    /// Copied shape items (Edit ▸ Copy with groups, paths, paints or path operations selected in
    /// a shape layer's Contents); Paste adds them to the selected shape layers.
    #[serde(skip)]
    pub contents_clipboard: Vec<effectcraft_project::PropGroup>,
    /// Copied masks (Edit ▸ Copy with masks selected); Paste adds them to the selected layers.
    #[serde(skip)]
    pub mask_clipboard: Vec<effectcraft_project::PropGroup>,
    /// Selected mask vertices (viewer Selection tool / pen).
    #[serde(default)]
    pub selected_vertices: Vec<VertexRef>,
    pub snapping: bool,
    /// Tools bar ▸ Snapping options (which features snap, Snap Edges Extended).
    #[serde(default)]
    pub snap_features: viewer::SnapFeatures,
    /// Last applied effect id (Effect ▸ last effect).
    pub last_effect: Option<String>,
    /// Viewer region of interest `[x, y, w, h]` in comp pixels (Composition ▸ Crop Comp to Region
    /// of Interest).
    #[serde(default)]
    pub region_of_interest: Option<[f64; 4]>,
    /// Property-link clipboard (Edit ▸ Copy with Property Links / Copy Expression Only).
    #[serde(skip)]
    pub link_clipboard: Option<LinkClip>,
    /// File ▸ Interpret Footage ▸ Remember Interpretation.
    #[serde(skip)]
    pub interpretation: Option<effectcraft_project::Footage>,
    /// Viewer 3D view per comp (Active Camera / Front / … / Custom View 3 and edited view cameras).
    #[serde(default)]
    pub views3d: std::collections::BTreeMap<ItemId, effectcraft_render::three_d::Views3D>,
    /// The comp ([`effectcraft_project::CompIds`]) that each id of [`Self::views3d`] stands for.
    #[serde(skip)]
    pub(crate) views3d_owners: std::collections::BTreeMap<ItemId, u64>,
    /// The 3D views of comps whose id another comp has now, by the comp's identity.
    #[serde(skip)]
    pub(crate) views3d_parked: std::collections::BTreeMap<u64, effectcraft_render::three_d::Views3D>,
    /// Batches running (`grouped` in `cmd/app_more.rs`): their undo states are kept apart from the
    /// history while they run, so [`Self::release_views3d`] waits until the last one ends.
    #[serde(skip)]
    pub(crate) views3d_batches: u32,
    /// Tracker panel ▸ Current Track: (tracked layer, tracker group uid) in the active comp.
    #[serde(default)]
    pub current_track: Option<(LayerId, Uid)>,
    /// Tracker panel ▸ Method in mask mode (Track Mask).
    #[serde(default)]
    pub mask_track_method: mask_track::MaskMethod,
    /// 3D Camera Tracker: the selected track points (ids) in the viewer.
    #[serde(default)]
    pub camera_points: Vec<u32>,
    /// Mask Interpolation panel options.
    #[serde(default)]
    pub mask_interp: commands::mask_interp::MaskInterpOptions,
    /// Paint and Brushes panel options (Brush, Clone Stamp and Eraser tools).
    #[serde(default)]
    pub paint: commands::paint::PaintOptions,
    /// Roto Brush and Refine Edge tool options.
    #[serde(default)]
    pub roto: roto::RotoOptions,
    /// Puppet tool options for new meshes.
    #[serde(default)]
    pub puppet: commands::puppet::PuppetOptions,
    /// The shape tools' and the Pen's options (Tool Creates Shape / Mask, Fill and Stroke).
    #[serde(default)]
    pub shape_tool: commands::shape_tool::ShapeTool,
    /// View ▸ Switch View Layout: 1, 2 or 4 views side by side in the Composition viewer.
    #[serde(default = "one_view")]
    pub view_layout: u8,
    /// View ▸ Switch View Layout ▸ Share View Options (grid, guides… in every view).
    #[serde(default)]
    pub share_view_options: bool,
    /// Layer ▸ Mask ▸ Hide Locked Masks (viewer outlines).
    #[serde(default)]
    pub hide_locked_masks: bool,
    /// On-canvas text editing (Type tool): the edited layer, selection and insertion style.
    #[serde(default)]
    pub text_edit: Option<commands::text_edit::TextEdit>,
    /// Text copied while editing (with its formatting), for Paste / Paste Text Formatting Only.
    #[serde(skip)]
    pub text_clipboard: Option<effectcraft_keyframe::TextDoc>,
    /// Composition viewer display options (Show Channel, exposure, snapshot, Fast Previews).
    #[serde(default)]
    pub viewer: commands::viewer_cmds::ViewOptions,
    /// Essential Graphics panel ▸ Primary composition (`None` = the active comp).
    #[serde(default)]
    pub essential_primary: Option<ItemId>,
    /// Essential Graphics panel ▸ Solo Supported Properties (the timeline shows only properties
    /// Essential Graphics can expose).
    #[serde(default)]
    pub essential_solo: bool,
    /// File ▸ Watch Folder: the folder being watched for projects to render (frontends call
    /// `file.watchFolder.poll` periodically while it is set).
    #[serde(default)]
    pub watch_folder: Option<String>,
    /// The Footage panel: the footage shown, its time and In/Out marks (source time).
    #[serde(default)]
    pub footage_panel: Option<commands::footage_panel::FootageView>,
    /// Media Browser: the folder shown and the favourites.
    #[serde(default)]
    pub media_browser: media_browser::BrowserState,
    /// Content-Aware Fill panel settings.
    #[serde(default)]
    pub content_fill: commands::content_fill::FillSettings,
    /// View ▸ Split with New Locked Viewer: the second viewer's comp and 3D view.
    #[serde(default)]
    pub locked_viewer: Option<commands::viewer_cmds::LockedViewer>,
}

impl EditorState {
    /// Make `comp` the active comp: the live selection is kept for the comp that was active, and
    /// the one kept for `comp` becomes the live one. A comp with nothing selected has no entry in
    /// [`Self::comp_selections`].
    pub(crate) fn switch_selection(&mut self, comp: Option<ItemId>) {
        let live = CompSelection {
            layers: std::mem::take(&mut self.selected_layers),
            props: std::mem::take(&mut self.selected_props),
            keys: std::mem::take(&mut self.selected_keys),
            vertices: std::mem::take(&mut self.selected_vertices),
        };
        if let Some(previous) = self.active_comp {
            if live.is_empty() {
                self.comp_selections.remove(&previous);
            } else {
                self.comp_selections.insert(previous, live);
            }
        }
        self.active_comp = comp;
        if let Some(own) = comp.and_then(|id| self.comp_selections.remove(&id)) {
            self.selected_layers = own.layers;
            self.selected_props = own.props;
            self.selected_keys = own.keys;
            self.selected_vertices = own.vertices;
        }
    }

    /// Whether the live selection is the one of comp `cid`: it is the active comp's, unless a
    /// command that takes a comp (`layer.select`) has put layers of another one there.
    fn live_selection_is_of(&self, project: &Project, cid: ItemId) -> bool {
        self.active_comp == Some(cid) || project.comp(cid).is_some_and(|c| self.selected_layers.iter().any(|l| c.layer(*l).is_some()))
    }

    /// Run `f` with the selection of comp `cid` as the live one, for a command that works in the
    /// comp it is given: what it selects belongs to that comp, and the active comp keeps its own.
    pub(crate) fn with_selection_of<T>(&mut self, project: &Project, cid: ItemId, f: impl FnOnce(&mut Self) -> T) -> T {
        let active = self.active_comp;
        self.enter_selection_of(project, cid);
        let out = f(self);
        if active != Some(cid) {
            self.switch_selection(active);
        }
        out
    }

    /// Make comp `cid` the active one with its selection live: the one kept for it, or the live one
    /// if that has layers of `cid` already.
    pub(crate) fn enter_selection_of(&mut self, project: &Project, cid: ItemId) {
        if self.live_selection_is_of(project, cid) {
            self.active_comp = Some(cid);
        } else {
            self.switch_selection(Some(cid));
        }
    }

    /// The selection kept for comp `cid`, `None` when the live one is its own or nothing is kept.
    fn kept_selection_of(&self, project: &Project, cid: ItemId) -> Option<&CompSelection> {
        if self.live_selection_is_of(project, cid) { None } else { self.comp_selections.get(&cid) }
    }

    /// The selected layers for a command that works in comp `cid` and names none. The caller leaves
    /// out layers of other comps: with nothing selected in `cid` these are the active comp's.
    pub(crate) fn layers_selected_in(&self, project: &Project, cid: ItemId) -> &[LayerId] {
        self.kept_selection_of(project, cid).map_or(&self.selected_layers, |sel| &sel.layers)
    }

    /// [`Self::layers_selected_in`] for the selected properties and groups.
    pub(crate) fn props_selected_in(&self, project: &Project, cid: ItemId) -> &[(LayerId, Uid)] {
        self.kept_selection_of(project, cid).map_or(&self.selected_props, |sel| &sel.props)
    }

    /// Make [`Self::views3d`] hold the views of the comps `project` has. A comp id is given out
    /// again after an undo, so the views kept under an id can be another comp's: they are set
    /// aside for that comp, and the comp that has the id now gets the views it was set aside with,
    /// or starts at the defaults. Call it whenever the project's comps may have changed.
    pub(crate) fn bind_views3d(&mut self, project: &effectcraft_project::Project) {
        for (id, _) in project.comps() {
            let Some(comp) = project.comp_ids.get(*id) else { continue };
            let Some(owner) = self.views3d_owners.insert(*id, comp).filter(|owner| *owner != comp) else { continue };
            if let Some(views) = self.views3d.remove(id) {
                self.views3d_parked.insert(owner, views);
            }
            if let Some(views) = self.views3d_parked.remove(&comp) {
                self.views3d.insert(*id, views);
            }
        }
    }

    /// Let go of the 3D views set aside for comps that no state of `history` (or `current`) has
    /// any more: the history dropped them (undo levels, a purge, a merged step), so nothing can
    /// bring those comps back. Call it after anything that drops history states.
    pub(crate) fn release_views3d(&mut self, history: &crate::history::History, current: &effectcraft_project::Project) {
        if self.views3d_parked.is_empty() || self.views3d_batches > 0 {
            return;
        }
        let mut reachable = std::collections::BTreeSet::new();
        let mut note = |project: &effectcraft_project::Project| {
            for (id, _) in project.comps() {
                reachable.extend(project.comp_ids.get(*id));
            }
        };
        note(current);
        for (_, project) in history.undo.iter().chain(&history.redo) {
            note(project);
        }
        for branch in &history.branches {
            note(&branch.parent);
            for (_, project) in &branch.steps {
                note(project);
            }
        }
        self.views3d_parked.retain(|comp, _| reachable.contains(comp));
    }

    pub(crate) fn clear_effect_clipboard_layer_references(&mut self, mut should_clear: impl FnMut(u64) -> bool) {
        let mut cleared = 0;
        for group in &mut self.effect_clipboard {
            group.walk_mut(&mut |prop| {
                for value in std::iter::once(&mut prop.value).chain(prop.keys.iter_mut().map(|key| &mut key.value)) {
                    if let effectcraft_keyframe::Value::Layer(input) = value
                        && input.is_some_and(&mut should_clear)
                    {
                        *input = None;
                        cleared += 1;
                    }
                }
            });
        }
        self.effect_clipboard_cleared_layer_references += cleared;
    }
}

fn one_view() -> u8 {
    1
}

/// What Copy with Property Links / Copy Expression Only put on the clipboard.
#[derive(Clone, Debug, PartialEq)]
pub enum LinkClip {
    /// Expressions that link back to the source properties: (match path, expression text).
    Links { relative: bool, links: Vec<(String, String)> },
    /// Expressions only: (match path, expression).
    Expressions(Vec<(String, effectcraft_project::Expression)>),
}
