//! Precomposition workflow: the Pre-compose dialog (Leave / Move all attributes, Adjust
//! composition duration, Open New Composition), the Composition Navigator bar above the viewer
//! (the flow of nested comps, click to open) and the Composition Mini-Flowchart popup (Tab).

use crate::controls::EditorUi as _;
use crate::i18n::{tr, tr_args};
use craft_ui::{
    choice::{Radio, RadioGroup},
    contract::{Bind, Props, ShowContainer},
};
use effectcraft_engine::project::{ItemId, LayerSource, Project};
use egui::{Align2, Color32, Rect, Sense, Stroke, pos2, vec2};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashMap;

use crate::theme::Tokens;
use crate::{Dialog, EffectcraftApp};

// ---------------------------------------------------------------- flow graph

/// Comps that contain a layer whose source is `cid` (upstream), in project order.
pub fn upstream(project: &Project, cid: ItemId) -> Vec<ItemId> {
    project.comps().filter(|(_, c)| c.layers.iter().any(|l| l.source == LayerSource::Comp { item: cid })).map(|(id, _)| *id).collect()
}

/// Comps used as layer sources in `cid` (downstream), first use first, without repeats.
pub fn downstream(project: &Project, cid: ItemId) -> Vec<ItemId> {
    let mut out = vec![];
    if let Some(c) = project.comp(cid) {
        for l in &c.layers {
            if let LayerSource::Comp { item } = l.source
                && !out.contains(&item)
                && project.comp(item).is_some()
            {
                out.push(item);
            }
        }
    }
    out
}

/// The navigator chain ending at `cid`: walk upstream, preferring comps opened most recently
/// (`open` is the open-comps order), stopping at a root or a cycle.
pub fn chain(project: &Project, cid: ItemId, open: &[ItemId]) -> Vec<ItemId> {
    let mut v = vec![cid];
    let mut cur = cid;
    while v.len() < 32 {
        let ups = upstream(project, cur);
        let Some(next) = open.iter().rev().find(|o| ups.contains(o)).or(ups.first()).copied() else { break };
        if v.contains(&next) {
            break;
        }
        v.push(next);
        cur = next;
    }
    v.reverse();
    v
}

fn name(project: &Project, id: ItemId) -> String {
    project.item(id).map(|i| i.name.clone()).unwrap_or_default()
}

// ---------------------------------------------------------------- Pre-compose dialog

#[derive(Clone, Debug, Default)]
pub struct PrecomposeDraft {
    pub layers: Vec<u64>,
    pub name: String,
    /// "Leave all attributes in" (only one footage/solid/precomp layer).
    pub leave: bool,
    pub can_leave: bool,
    pub layer_name: String,
    pub adjust: bool,
    pub open: bool,
}

/// Open the Pre-compose dialog for the selected (or given) layers.
pub fn open(app: &mut EffectcraftApp, p: &serde_json::Value) -> Result<(), String> {
    let s = &app.session;
    let c = s.active_comp().ok_or("no composition is open")?;
    let layers: Vec<u64> = match p.get("layers").and_then(|v| v.as_array()) {
        Some(a) => a.iter().filter_map(|v| v.as_u64()).collect(),
        None => s.state.selected_layers.iter().map(|l| l.0).collect(),
    };
    if layers.is_empty() {
        return Err("select the layers to pre-compose".into());
    }
    let first = c.layer(effectcraft_engine::project::LayerId(layers[0]));
    let can_leave = layers.len() == 1 && first.is_some_and(|l| l.source.item().is_some());
    let n = s.project.comps().count() + 1;
    let base = if layers.len() == 1 { first.map(|l| format!("{} Comp 1", l.name)) } else { None };
    app.dialog_state.precompose = PrecomposeDraft {
        layers,
        name: base.unwrap_or_else(|| format!("Pre-comp {n}")),
        leave: false,
        can_leave,
        layer_name: first.map(|l| l.name.clone()).unwrap_or_default(),
        adjust: false,
        open: true,
    };
    app.dialog = Some(Dialog::Precompose);
    Ok(())
}

/// The `layer.precompose` parameters of the dialog.
pub fn draft_params(d: &PrecomposeDraft) -> serde_json::Value {
    json!({
        "layers": d.layers,
        "name": d.name,
        "mode": if d.leave && d.can_leave { "leave" } else { "move" },
        "adjustDuration": d.adjust && !(d.leave && d.can_leave),
        "open": d.open,
    })
}

pub fn dialog(app: &mut EffectcraftApp, ctx: &egui::Context, t: &Tokens) {
    let mut d = app.dialog_state.precompose.clone();
    let (mut ok, mut cancel) = (false, false);
    super::dialogs::modal(ctx, "Pre-compose", vec2(520.0, 360.0), t, |ui| {
        ui.horizontal(|ui| {
            ui.caption(tr("New composition name:"));
            let (r, submitted, escaped) = crate::controls::Input::new(&mut d.name).desired_width(260.0).name(ui);
            ok |= submitted;
            cancel |= escaped;
            app.auto.add("dialog.precompose.name", r.rect, "New composition name");
        });
        ui.add_space(10.0);
        RadioGroup::new(tr("Pre-compose"), Bind::bound(&mut d.leave)).show(ui, |ui, _| {
            ui.add_enabled_ui(d.can_leave, |ui| {
                let r = crate::controls::radio(ui, Radio::new(true).label(tr_args("Leave all attributes in \"{}\"", &[&d.layer_name])));
                app.auto.add("dialog.precompose.leave", r.rect, "Leave all attributes");
                ui.caption(
                    egui::RichText::new(format!(
                        "Use this option to create a new intermediate composition with only \"{}\" in it. The new composition will become the source to the current layer.",
                        d.layer_name
                    ))
                    .color(t.text_dim)
                    .size(11.0),
                );
            });
            ui.add_space(6.0);
            let r = crate::controls::radio(ui, Radio::new(false).label(tr("Move all attributes into the new composition")));
            app.auto.add("dialog.precompose.move", r.rect, "Move all attributes");
            ui.caption(
                egui::RichText::new(tr("Use this option to place the currently selected layers together into a new intermediate composition."))
                    .color(t.text_dim)
                    .size(11.0),
            );
        });
        ui.add_space(4.0);
        ui.add_enabled_ui(!d.leave, |ui| {
            let r = crate::widgets::labelled_checkbox(ui, &mut d.adjust, tr("Adjust composition duration to the time span of the selected layers"));
            app.auto.add("dialog.precompose.adjust", r.rect, "Adjust composition duration");
        });
        ui.add_space(8.0);
        let r = crate::widgets::labelled_checkbox(ui, &mut d.open, tr("Open New Composition"));
        app.auto.add("dialog.precompose.open", r.rect, "Open New Composition");
        ui.add_space(14.0);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let r = ui.add(crate::controls::Action::new(egui::RichText::new(tr("   OK   ")).color(Color32::WHITE)).fill(t.accent));
            app.auto.add("dialog.precompose.ok", r.rect, "OK");
            ok |= r.clicked();
            let r = ui.action(tr("Cancel"));
            app.auto.add("dialog.precompose.cancel", r.rect, "Cancel");
            cancel |= r.clicked();
        });
    });
    app.dialog_state.precompose = d.clone();
    if ok || super::dialogs::ui_enter(ctx) {
        if let Err(e) = app.session.execute("layer.precompose", draft_params(&d)) {
            app.ui.status = e.to_string();
        }
        cancel = true;
    }
    if cancel {
        app.dialog = None;
    }
}

// ---------------------------------------------------------------- navigator + mini-flowchart

/// Height of the Composition Navigator bar.
pub const NAV_H: f32 = 22.0;

/// Whether the active comp has a flow to show (it is nested somewhere or nests others).
pub fn has_flow(app: &EffectcraftApp) -> bool {
    app.session.active_comp_id().is_some_and(|c| !upstream(&app.session.project, c).is_empty() || !downstream(&app.session.project, c).is_empty())
}

/// The Composition Navigator bar: the upstream chain › active comp › (dim) its precomps.
pub fn navigator(app: &mut EffectcraftApp, ui: &mut egui::Ui, rect: Rect) {
    let t = app.tokens;
    let Some(cid) = app.session.active_comp_id() else { return };
    let p = ui.painter().with_clip_rect(rect);
    p.rect_filled(rect, 0.0, t.panel_bg);
    p.line_segment([rect.left_bottom(), rect.right_bottom()], Stroke::new(1.0, t.separator));
    let proj = app.session.project.clone();
    let ch = chain(&proj, cid, &app.session.state.open_comps);
    let down = downstream(&proj, cid);
    let mut x = rect.min.x + 10.0;
    let cy = rect.center().y;
    let mut open: Option<ItemId> = None;
    let items: Vec<(ItemId, bool)> = ch.iter().map(|c| (*c, false)).chain(down.iter().take(1).map(|c| (*c, true))).collect();
    for (i, (id, downstream_item)) in items.iter().enumerate() {
        if i > 0 {
            crate::icons::paint(&p, Rect::from_center_size(pos2(x + 6.0, cy), vec2(8.0, 8.0)), crate::icons::Icon::ChevronRight, t.text_faint);
            x += 16.0;
        }
        let active = *id == cid;
        let label = name(&proj, *id);
        let col = if active {
            t.tab_text_active
        } else if *downstream_item {
            t.text_faint
        } else {
            t.text_dim
        };
        let g = p.layout_no_wrap(label.clone(), Tokens::ui(11.5), col);
        let r = Rect::from_min_size(pos2(x, rect.min.y + 2.0), vec2(g.size().x + 12.0, rect.height() - 4.0));
        let resp = ui.interact(r, egui::Id::unique(("comp-nav", id.0)), Sense::click());
        if active {
            p.rect_filled(r, 3.0, t.row_selected);
        } else if resp.hovered() {
            p.rect_filled(r, 3.0, t.hover);
        }
        p.galley(pos2(r.min.x + 6.0, cy - g.size().y / 2.0), g, col);
        app.auto.add(&format!("viewer.navigator.{}", id.0), r, &label);
        if resp.clicked() && !active {
            open = Some(*id);
        }
        x = r.max.x + 2.0;
    }
    let fr = Rect::from_min_size(pos2(rect.max.x - 26.0, rect.min.y + 2.0), vec2(22.0, rect.height() - 4.0));
    if crate::widgets::icon_button(ui, fr, crate::icons::Icon::Flowchart, false, &t, egui::Id::unique("comp-nav-flow"))
        .on_hover_text(tr("Composition Mini-Flowchart"))
        .clicked()
    {
        open_mini(app, [fr.max.x, fr.max.y + 2.0], true);
    }
    app.auto.add("viewer.navigator.flowchart", fr, "Composition Mini-Flowchart");
    if let Some(id) = open {
        app.session.open_comp(id);
    }
}

// ---------------------------------------------------------------- Composition Mini-Flowchart

/// Columns the Mini-Flowchart expands to on each side of the active comp: a deeper (or cyclic)
/// nesting stops here.
pub const MINI_MAX_DEPTH: usize = 12;
/// Nodes per Mini-Flowchart column.
pub const MINI_MAX_COLUMN: usize = 64;

/// A Mini-Flowchart node: the side of the active comp (`up`: the comps that nest it, drawn on the
/// left; else the comps it nests, on the right) and the comps from the active one outward. The
/// empty path is the active comp itself.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MiniNode {
    #[serde(default)]
    pub up: bool,
    #[serde(default)]
    pub path: Vec<u64>,
}

impl MiniNode {
    /// The active comp (the centre node).
    pub fn is_centre(&self) -> bool {
        self.path.is_empty()
    }

    /// The node one level closer to the active comp.
    pub fn parent(&self) -> MiniNode {
        let mut path = self.path.clone();
        path.pop();
        if path.is_empty() { MiniNode::default() } else { MiniNode { up: self.up, path } }
    }

    /// Whether `self` lies inside the branch of `other` (or is it).
    fn within(&self, other: &MiniNode) -> bool {
        self.up == other.up && self.path.starts_with(&other.path)
    }

    /// The node's automation id (`flowchart.mini.up.<comp>.<comp>…`, `flowchart.mini.down.…`).
    pub fn automation_id(&self) -> String {
        let path: Vec<String> = self.path.iter().map(u64::to_string).collect();
        format!("flowchart.mini.{}.{}", if self.up { "up" } else { "down" }, path.join("."))
    }
}

/// The open Mini-Flowchart's focus (the comp the camera is on) and expanded branches.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct MiniFlowState {
    /// The comp it was opened for (another active comp starts over).
    #[serde(default)]
    pub comp: Option<u64>,
    /// Hang below its anchor, right-aligned (the navigator button), instead of centring on it.
    #[serde(default)]
    pub below: bool,
    /// The selected comp, drawn in the centre with its own branches on both sides (`None`: the
    /// active comp). The arrow keys move it.
    #[serde(default)]
    pub focus: Option<u64>,
    /// The comp the focus came from and whether the focus nests it (`true`: it moved to a comp
    /// that uses the previous one). The previous comp's other comps on that side are the focus's
    /// siblings (Up / Down step to them; only the focus is drawn in the centre).
    #[serde(default)]
    pub from: Option<(u64, bool)>,
    /// Nodes whose next level is shown (paths from the focus).
    #[serde(default)]
    pub expanded: Vec<MiniNode>,
    /// The widget that had the keyboard focus when Tab opened it: it gets the focus back on close.
    #[serde(skip)]
    pub restore: Option<egui::Id>,
    /// The focus, column counts and tallest column the focused pill was last scrolled into view
    /// for: a new focus, a level shown or hidden, or a column growing taller reveals it once,
    /// then manual scrolling is left alone.
    #[serde(skip)]
    pub revealed: Option<(u64, usize, usize, usize)>,
}

/// A node of a Mini-Flowchart column.
#[derive(Clone, Debug, PartialEq)]
pub struct MiniEntry {
    pub key: MiniNode,
    pub id: ItemId,
    /// It has a further level on its side (it shows an expand arrow).
    pub more: bool,
    /// That level is shown.
    pub open: bool,
}

/// Which comps nest which, from one pass over the layers.
struct NestGraph {
    up: HashMap<u64, Vec<ItemId>>,
    down: HashMap<u64, Vec<ItemId>>,
}

impl NestGraph {
    fn new(project: &Project) -> Self {
        let mut g = NestGraph { up: HashMap::new(), down: HashMap::new() };
        for (id, c) in project.comps() {
            for l in &c.layers {
                if let LayerSource::Comp { item } = l.source
                    && project.comp(item).is_some()
                {
                    let down = g.down.entry(id.0).or_default();
                    if !down.contains(&item) {
                        down.push(item);
                    }
                    let up = g.up.entry(item.0).or_default();
                    if !up.contains(id) {
                        up.push(*id);
                    }
                }
            }
        }
        g
    }

    /// The next level from `id` on one side, without the active comp and the comps already on the
    /// branch (a cyclic nesting ends there).
    fn next(&self, cid: ItemId, path: &[u64], id: ItemId, up: bool) -> Vec<ItemId> {
        let map = if up { &self.up } else { &self.down };
        map.get(&id.0).map(|v| v.iter().filter(|n| **n != cid && !path.contains(&n.0)).copied().collect()).unwrap_or_default()
    }

    /// The columns on one side of `cid`, outward: the first level, and the next level of every
    /// expanded node, at most [`MINI_MAX_DEPTH`] columns of [`MINI_MAX_COLUMN`] nodes.
    fn columns(&self, cid: ItemId, up: bool, expanded: &[MiniNode]) -> Vec<Vec<MiniEntry>> {
        let is_open = |path: &[u64]| expanded.iter().any(|e| e.up == up && e.path == path);
        let mut cols: Vec<Vec<MiniEntry>> = Vec::new();
        let mut frontier: Vec<(Vec<u64>, ItemId)> = vec![(Vec::new(), cid)];
        for depth in 0..MINI_MAX_DEPTH {
            let mut col = Vec::new();
            'parents: for (path, id) in &frontier {
                if depth > 0 && !is_open(path) {
                    continue;
                }
                for n in self.next(cid, path, *id, up) {
                    if col.len() >= MINI_MAX_COLUMN {
                        break 'parents;
                    }
                    let mut p = path.clone();
                    p.push(n.0);
                    let more = depth + 1 < MINI_MAX_DEPTH && !self.next(cid, &p, n, up).is_empty();
                    let open = more && is_open(&p);
                    col.push(MiniEntry { key: MiniNode { up, path: p }, id: n, more, open });
                }
            }
            if col.is_empty() {
                break;
            }
            frontier = col.iter().map(|e| (e.key.path.clone(), e.id)).collect();
            cols.push(col);
        }
        cols
    }
}

/// The Mini-Flowchart's columns on one side of `cid` (`up`: the comps that nest it), outward from
/// it, for the given expanded nodes.
pub fn mini_columns(project: &Project, cid: ItemId, up: bool, expanded: &[MiniNode]) -> Vec<Vec<MiniEntry>> {
    NestGraph::new(project).columns(cid, up, expanded)
}

/// Layout constants of the Mini-Flowchart.
const MINI_COL_W: f32 = 105.0;
const MINI_GAP: f32 = 45.0;
const MINI_ROW: f32 = 24.0;

/// What the Mini-Flowchart shows around its focus comp.
pub struct MiniLayout {
    /// The focus comp (the centre, where the camera is).
    pub focus: ItemId,
    /// The comps that nest the focus (left), outward.
    pub ups: Vec<Vec<MiniEntry>>,
    /// The comps the focus nests (right), outward.
    pub downs: Vec<Vec<MiniEntry>>,
    /// The focus and its siblings (the other comps the previous focus is linked to on that side),
    /// the focus at `centre`: Up / Down step along it. Only the focus is drawn in the centre, so the
    /// list is not capped at [`MINI_MAX_COLUMN`]: every sibling stays reachable by keyboard.
    pub column: Vec<ItemId>,
    pub centre: usize,
}

/// The Mini-Flowchart around the state's focus (the active comp `cid` until the arrows move it).
pub fn mini_layout(project: &Project, cid: ItemId, state: &MiniFlowState) -> MiniLayout {
    mini_layout_in(&NestGraph::new(project), project, cid, state)
}

/// The comp the Mini-Flowchart is on: the state's focus while that comp still exists, else the
/// active comp `cid`. The popup draws it in the centre and Enter opens it, so a stale focus (its
/// comp deleted) never opens something other than what is shown.
pub fn mini_focus(project: &Project, cid: ItemId, state: &MiniFlowState) -> ItemId {
    state.focus.map(ItemId).filter(|f| project.comp(*f).is_some()).unwrap_or(cid)
}

fn mini_layout_in(g: &NestGraph, project: &Project, cid: ItemId, state: &MiniFlowState) -> MiniLayout {
    let focus = mini_focus(project, cid, state);
    let ups = g.columns(focus, true, &state.expanded);
    let downs = g.columns(focus, false, &state.expanded);
    let mut column: Vec<ItemId> = match state.from {
        Some((prev, up)) if focus != cid || state.focus.is_some() => {
            let map = if up { &g.up } else { &g.down };
            map.get(&prev).cloned().unwrap_or_default()
        }
        _ => Vec::new(),
    };
    if !column.contains(&focus) {
        column = vec![focus];
    }
    let centre = column.iter().position(|c| *c == focus).unwrap_or(0);
    MiniLayout { focus, ups, downs, column, centre }
}

impl MiniLayout {
    /// A node's centre relative to the flowchart's centre, from its column (0 = the left one),
    /// row and the column's length.
    fn offset(&self, col: usize, row: usize, len: usize) -> egui::Vec2 {
        let cols = (self.ups.len() + 1 + self.downs.len()) as f32;
        let x = (col as f32 - (cols - 1.0) / 2.0) * (MINI_COL_W + MINI_GAP);
        let y = (row as f32 - (len.max(1) as f32 - 1.0) / 2.0) * MINI_ROW;
        vec2(x, y)
    }

    /// The focus's centre relative to the flowchart's centre (alone in its column).
    fn focus_offset(&self) -> egui::Vec2 {
        self.offset(self.ups.len(), 0, 1)
    }
}

/// Move the Mini-Flowchart's focus with an arrow key, as in After Effects: the comp it arrives on
/// becomes the centre, showing all its branches at once (the comps that use it on the left, the
/// comps it uses on the right). Left / Right step to a comp that uses / is used by the focus (back
/// to the previous one first), Up / Down to its siblings (the previous comp's other comps on that
/// side), each drawn alone in the centre when it is the focus. The steps follow the whole nesting,
/// not the columns drawn: a comp past a column's [`MINI_MAX_COLUMN`] nodes or past
/// [`MINI_MAX_DEPTH`] levels is reached from its neighbour.
pub fn mini_nav(state: &mut MiniFlowState, key: egui::Key, project: &Project, cid: ItemId) {
    use egui::Key::{ArrowDown, ArrowLeft, ArrowRight, ArrowUp};
    let g = NestGraph::new(project);
    let l = mini_layout_in(&g, project, cid, state);
    // The focus's first level on one side, uncapped: back to the comp the focus came from when it
    // is there (even past the drawn column's cap), else the first.
    let first = |up: bool, back: Option<u64>| -> Option<ItemId> {
        let all = g.next(l.focus, &[], l.focus, up);
        let i = back.and_then(|b| all.iter().position(|e| e.0 == b)).unwrap_or(0);
        all.get(i).copied()
    };
    let (target, from) = match key {
        ArrowLeft => {
            let back = state.from.filter(|(_, up)| !*up).map(|(p, _)| p);
            let Some(id) = first(true, back) else { return };
            (id, Some((l.focus.0, true)))
        }
        ArrowRight => {
            let back = state.from.filter(|(_, up)| *up).map(|(p, _)| p);
            let Some(id) = first(false, back) else { return };
            (id, Some((l.focus.0, false)))
        }
        ArrowUp | ArrowDown => {
            let i = if key == ArrowUp { l.centre.checked_sub(1) } else { Some(l.centre + 1) };
            let Some(id) = i.and_then(|i| l.column.get(i).copied()) else { return };
            (id, state.from)
        }
        _ => return,
    };
    state.focus = Some(target.0);
    state.from = from;
    state.expanded.clear();
}

/// Expand or collapse a node's next level (collapsing forgets the expanded nodes inside it).
pub fn mini_toggle(state: &mut MiniFlowState, key: &MiniNode) {
    if key.is_centre() {
        return;
    }
    if state.expanded.contains(key) {
        state.expanded.retain(|e| !e.within(key));
    } else {
        state.expanded.push(key.clone());
    }
}

/// Open the Mini-Flowchart for the active comp, centred on `at` (`below`: hanging below it).
pub fn open_mini(app: &mut EffectcraftApp, at: [f32; 2], below: bool) {
    app.ui.mini_flowchart = Some(at);
    app.ui.mini_flow = MiniFlowState { comp: app.session.active_comp_id().map(|c| c.0), below, ..Default::default() };
}

/// Close the Mini-Flowchart and give the keyboard focus back to the widget that had it when Tab
/// opened it.
pub fn close_mini(app: &mut EffectcraftApp, ctx: &egui::Context) {
    let pill = mini_focus_widget(ctx);
    ctx.data_mut(|d| d.remove::<egui::Id>(mini_focus_slot()));
    if let Some(id) = app.ui.mini_flow.restore.take() {
        ctx.memory_mut(|m| m.request_focus(id));
    } else if let Some(pill) = pill {
        ctx.memory_mut(|m| m.surrender_focus(pill));
    }
    app.ui.mini_flowchart = None;
    app.ui.mini_flow = MiniFlowState::default();
}

fn mini_focus_slot() -> egui::Id {
    egui::Id::unique("mini-flowchart-focus-pill")
}

/// The open Mini-Flowchart's focused pill, which holds egui's keyboard focus while it is open (the
/// arrows move both, so screen readers follow the selection). It reads only the popup's own keys:
/// the app's shortcuts still run ([`crate::framework::focused_widget`] leaves it out).
pub fn mini_focus_widget(ctx: &egui::Context) -> Option<egui::Id> {
    ctx.data(|d| d.get_temp::<egui::Id>(mini_focus_slot()))
}

/// The open Mini-Flowchart's comp; closes it when no comp is active.
fn mini_comp(app: &mut EffectcraftApp, ctx: &egui::Context) -> Option<ItemId> {
    app.ui.mini_flowchart?;
    let Some(cid) = app.session.active_comp_id() else {
        close_mini(app, ctx);
        return None;
    };
    if app.ui.mini_flow.comp != Some(cid.0) {
        let (below, restore) = (app.ui.mini_flow.below, app.ui.mini_flow.restore);
        app.ui.mini_flow = MiniFlowState { comp: Some(cid.0), below, restore, ..Default::default() };
    }
    Some(cid)
}

/// Whether this frame has a press of `key` with no modifier held.
fn plain_key(e: &egui::Event, key: egui::Key) -> bool {
    matches!(e, egui::Event::Key { key: k, pressed: true, modifiers, .. } if *k == key && !modifiers.any())
}

/// Take this frame's unmodified presses of `key`. With Ctrl, Alt or Shift held the key is left
/// alone for the shortcuts (Shift+Arrow nudges, Ctrl+Arrow moves in time).
fn take_plain(ctx: &egui::Context, key: egui::Key) -> bool {
    ctx.input_mut(|i| {
        let n = i.events.len();
        i.events.retain(|e| !plain_key(e, key));
        i.events.len() != n
    })
}

/// Space: show one more level of every shown comp that has one; once every level is shown, fold
/// them all back (the keyboard's expand arrows).
pub fn mini_expand_ring(state: &mut MiniFlowState, project: &Project, cid: ItemId) {
    let l = mini_layout(project, cid, state);
    let closed: Vec<MiniNode> = l.ups.iter().chain(&l.downs).flatten().filter(|e| e.more && !e.open).map(|e| e.key.clone()).collect();
    if closed.is_empty() {
        state.expanded.clear();
    } else {
        state.expanded.extend(closed);
    }
}

/// Whether a modal dialog has the keyboard: an app dialog, a modal framework dialog (on
/// `app.framework_dialogs`), or a modal ScriptUI window (which lives in `session.script_ui.windows`,
/// not `app.dialog`). The Mini-Flowchart then takes no keys and requests no focus.
pub fn modal_open(app: &EffectcraftApp) -> bool {
    app.dialog.is_some() || app.framework_dialogs.shows_modal() || crate::panels::scriptui_view::modal_window_open(app)
}

/// The open Mini-Flowchart's keys, before the panels and the shortcuts see them: the arrows move
/// the focus, Space shows one more level, Enter opens the focused comp, Escape or Tab closes it.
/// Only unmodified presses are the popup's.
pub fn mini_flowchart_keys(app: &mut EffectcraftApp, ctx: &egui::Context) {
    use egui::Key::{ArrowDown, ArrowLeft, ArrowRight, ArrowUp, Enter, Escape, Space, Tab};
    let Some(cid) = mini_comp(app, ctx) else { return };
    if modal_open(app) {
        // The dialog has the keyboard. The focused pill gives it up before the widgets read this
        // pass's input: egui moves the focus on from it with Tab and the arrows, and a focused
        // widget takes Enter and Space as a click (which would open a comp behind the dialog).
        if let Some(pill) = mini_focus_widget(ctx) {
            ctx.memory_mut(|m| m.surrender_focus(pill));
        }
        return;
    }
    let keys = [Escape, Tab, Enter, Space, ArrowLeft, ArrowRight, ArrowUp, ArrowDown];
    if !ctx.input(|i| i.events.iter().any(|e| keys.iter().any(|k| plain_key(e, *k)))) {
        return;
    }
    // These keys are the popup's: no keyboard-focus move behind it.
    ctx.memory_mut(|m| m.move_focus(egui::FocusDirection::None));
    let (escape, tab) = (take_plain(ctx, Escape), take_plain(ctx, Tab));
    if escape || tab {
        close_mini(app, ctx);
        return;
    }
    let project = app.session.project.clone();
    for key in [ArrowLeft, ArrowRight, ArrowUp, ArrowDown] {
        if take_plain(ctx, key) {
            mini_nav(&mut app.ui.mini_flow, key, &project, cid);
        }
    }
    if take_plain(ctx, Space) {
        mini_expand_ring(&mut app.ui.mini_flow, &project, cid);
    }
    if take_plain(ctx, Enter) {
        // The comp drawn in the centre: a stale focus (its comp deleted) falls back to the active
        // comp there, so Enter opens nothing else.
        let target = Some(mini_focus(&project, cid, &app.ui.mini_flow)).filter(|f| *f != cid);
        close_mini(app, ctx);
        if let Some(id) = target {
            app.session.open_comp(id);
        }
    }
}

/// Mini-Flowchart geometry: a comp's pill height, an edge stub's size, the gap between a pill and
/// its stub, the popup's margin and the comp names' size.
const MINI_NODE_H: f32 = 17.0;
const MINI_STUB_W: f32 = 18.0;
const MINI_STUB_H: f32 = 15.0;
const MINI_STUB_GAP: f32 = 3.0;
const MINI_MARGIN: f32 = 7.0;
const MINI_TEXT: f32 = 8.5;

/// What an edge stub at a comp's outer side says: the chain goes on (click or Space shows it),
/// that level is shown (click hides it), or the chain ends there.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Stub {
    More,
    Shown,
    End,
}

/// A drawn Mini-Flowchart comp. `role`: 0 the focus, 2 another comp.
struct Placed {
    entry: MiniEntry,
    rect: Rect,
    role: u8,
    /// Index in the placed list of the comp this one's link comes from (`None`: the focus).
    parent: Option<usize>,
}

impl Placed {
    /// The stub on the comp's outer side (left for the comps that nest the focus), if any.
    fn stub(&self) -> Option<(Rect, Stub)> {
        if self.role != 2 {
            return None;
        }
        let kind = match (self.entry.more, self.entry.open) {
            (true, true) => Stub::Shown,
            (true, false) => Stub::More,
            _ => Stub::End,
        };
        Some((stub_rect(self.rect, self.entry.key.up), kind))
    }

    /// Where links to the comp's next level meet it: the outer end of its stub.
    fn outer(&self) -> egui::Pos2 {
        let r = self.stub().map(|(s, _)| s).unwrap_or(self.rect);
        if self.entry.key.up { r.left_center() } else { r.right_center() }
    }
}

fn stub_rect(r: Rect, left: bool) -> Rect {
    let x = if left { r.min.x - MINI_STUB_GAP - MINI_STUB_W } else { r.max.x + MINI_STUB_GAP };
    Rect::from_min_size(pos2(x, r.center().y - MINI_STUB_H / 2.0), vec2(MINI_STUB_W, MINI_STUB_H))
}

/// A link the way a nested comp flows into the comp that uses it: a curve from `a` to `b` with
/// level ends, and an arrowhead at `b`.
fn mini_link(p: &egui::Painter, a: egui::Pos2, b: egui::Pos2, color: Color32) {
    let mx = (a.x + b.x) / 2.0;
    let dir = if b.x < a.x { -1.0 } else { 1.0 };
    let tip = b;
    let base = pos2(b.x - dir * 5.0, b.y);
    let curve = [a, pos2(mx, a.y), pos2(mx, b.y), base];
    p.add(egui::epaint::CubicBezierShape::from_points_stroke(curve, false, Color32::TRANSPARENT, Stroke::new(1.25, color)));
    p.add(egui::Shape::convex_polygon(vec![tip, pos2(base.x, b.y - 3.0), pos2(base.x, b.y + 3.0)], color, Stroke::NONE));
}

/// Paint a stub (an arrow, a joined line or an end bar); a stub with a next level is a button.
fn mini_stub(ui: &mut egui::Ui, t: &Tokens, s: Rect, left: bool, kind: Stub, key: &MiniNode) -> (bool, Option<(String, Rect, String)>) {
    let p = ui.painter().clone();
    let resp = (kind != Stub::End).then(|| ui.interact(s, egui::Id::unique(("mfc-stub", key.up, key.path.clone())), Sense::click()));
    let hovered = resp.as_ref().is_some_and(egui::Response::hovered);
    p.rect_filled(s, s.height() / 2.0, if hovered { t.row_selected } else { t.hover });
    let (inner, outer) = if left { (s.right_center(), s.left_center()) } else { (s.left_center(), s.right_center()) };
    let (inner, outer) = (inner + vec2(if left { -3.0 } else { 3.0 }, 0.0), outer + vec2(if left { 3.5 } else { -3.5 }, 0.0));
    let stroke = Stroke::new(1.25, t.text_dim);
    match kind {
        // The picture flows leftward: on the left a comp's parents are further out, on the right
        // its precomps come in from further out.
        Stub::More => {
            let (a, b) = if left { (inner, outer) } else { (outer, inner) };
            mini_link(&p, a, b, t.text_dim);
        }
        Stub::Shown => {
            p.line_segment([inner, outer], stroke);
            p.circle_filled(s.center(), 2.0, t.text_dim);
        }
        Stub::End => {
            p.line_segment([inner, outer], stroke);
            p.line_segment([outer - vec2(0.0, 4.0), outer + vec2(0.0, 4.0)], stroke);
        }
    }
    let Some(resp) = resp else { return (false, None) };
    let label = if kind == Stub::Shown { tr("Collapse") } else { tr("Expand") };
    crate::a11y::disclosure(&resp, label, kind == Stub::Shown);
    let clicked = resp.on_hover_text(label).clicked();
    (clicked, Some((format!("{}.expand", key.automation_id()), s, label.to_string())))
}

/// Paint a comp's pill: the focus has a double accent ring, the open comp an accent outline. A
/// name that doesn't fit ends in an ellipsis and shows whole on hover.
fn mini_pill(ui: &mut egui::Ui, t: &Tokens, r: Rect, label: &str, focus: bool, active: bool, id: egui::Id) -> egui::Response {
    let p = ui.painter().clone();
    let resp = ui.interact(r, id, Sense::click());
    let rad = r.height() / 2.0;
    p.rect_filled(r, rad, if focus || resp.hovered() { t.row_selected } else { t.hover });
    let ring = if focus || active { Stroke::new(if focus { 2.0 } else { 1.5 }, t.accent) } else { Stroke::new(1.0, t.text_faint) };
    p.rect_stroke(r, rad, ring, egui::StrokeKind::Inside);
    if focus {
        p.rect_stroke(r.expand(3.0), rad + 3.0, Stroke::new(1.5, t.accent), egui::StrokeKind::Inside);
    }
    let col = if focus { t.tab_text_active } else { t.text };
    let mut job = egui::text::LayoutJob::simple_singleline(label.to_owned(), Tokens::ui(MINI_TEXT), col);
    job.wrap = egui::text::TextWrapping::truncate_at_width(r.width() - 12.0);
    let galley = p.layout_job(job);
    let elided = galley.elided;
    p.galley(r.center() - galley.size() / 2.0, galley, col);
    if elided { resp.on_hover_text(label) } else { resp }
}

/// The comp a link from the focus is drawn in the accent for: the one the arrows came from, else
/// (at first) the comp the Composition Navigator shows before the open one. The flag is the side
/// it is on (`true`: the comps that nest the focus).
fn mini_came_from(app: &EffectcraftApp, proj: &Project, cid: ItemId, focus: ItemId) -> Option<(u64, bool)> {
    match app.ui.mini_flow.from {
        Some((prev, up)) => Some((prev, !up)),
        None if focus == cid => chain(proj, cid, &app.session.state.open_comps).iter().rev().nth(1).map(|p| (p.0, true)),
        None => None,
    }
}

/// Place every comp of the layout in `rect`: the focus alone in the centre, then each column
/// outward.
fn mini_place(l: &MiniLayout, rect: Rect) -> Vec<Placed> {
    let place = |c: usize, i: usize, n: usize| Rect::from_center_size(rect.center() + l.offset(c, i, n), vec2(MINI_COL_W, MINI_NODE_H));
    let centre = MiniEntry { key: MiniNode::default(), id: l.focus, more: false, open: false };
    let mut out = vec![Placed { entry: centre, rect: place(l.ups.len(), 0, 1), role: 0, parent: None }];
    // Each column's parents are in the column before it, so one index of the nodes placed so far
    // gives every comp its parent without searching the list again.
    let mut index: std::collections::HashMap<(bool, Vec<u64>), usize> = std::collections::HashMap::new();
    let mut push = |out: &mut Vec<Placed>, e: &MiniEntry, rect: Rect| {
        let parent = e.key.parent();
        let parent = if parent.is_centre() { Some(0) } else { index.get(&(parent.up, parent.path)).copied() };
        index.insert((e.key.up, e.key.path.clone()), out.len());
        out.push(Placed { entry: e.clone(), rect, role: 2, parent });
    };
    for (k, col) in l.ups.iter().enumerate() {
        for (i, e) in col.iter().enumerate() {
            push(&mut out, e, place(l.ups.len() - 1 - k, i, col.len()));
        }
    }
    for (k, col) in l.downs.iter().enumerate() {
        for (i, e) in col.iter().enumerate() {
            push(&mut out, e, place(l.ups.len() + 1 + k, i, col.len()));
        }
    }
    out
}

/// Draw the links under the comps: every comp to the comp one level in, and the link back the way
/// the focus came in the accent.
fn mini_links(app: &EffectcraftApp, p: &egui::Painter, placed: &[Placed], came: Option<(u64, bool)>) {
    let t = &app.tokens;
    let mid = placed[0].rect;
    for e in placed.iter().filter(|e| e.role == 2) {
        let Some(parent) = e.parent else { continue };
        let root = parent == 0;
        let pr = if root {
            if e.entry.key.up { mid.left_center() } else { mid.right_center() }
        } else {
            let Some(p) = placed.get(parent) else { continue };
            p.outer()
        };
        let hot = root && came == Some((e.entry.id.0, e.entry.key.up));
        let color = if hot { t.accent } else { t.text_dim };
        if e.entry.key.up {
            mini_link(p, pr, e.rect.right_center(), color);
        } else {
            mini_link(p, e.rect.left_center(), pr, color);
        }
    }
}

/// What a click in the Mini-Flowchart asked for.
#[derive(Default)]
struct MiniClick {
    open: Option<ItemId>,
    toggle: Option<MiniNode>,
    close: bool,
}

/// Draw the comps and their stubs; returns the click and the automation entries.
fn mini_nodes(
    ui: &mut egui::Ui,
    app: &EffectcraftApp,
    proj: &Project,
    cid: ItemId,
    l: &MiniLayout,
    placed: &[Placed],
    reveal: bool,
) -> (MiniClick, Vec<(String, Rect, String)>) {
    let t = app.tokens;
    let mut click = MiniClick::default();
    let mut autos = Vec::new();
    let mut named: std::collections::HashSet<u64> = std::collections::HashSet::new();
    // The focus has an end bar on a side with nothing on it.
    let focus = &placed[0];
    for (left, none) in [(true, l.ups.is_empty()), (false, l.downs.is_empty())] {
        if none {
            mini_stub(ui, &t, stub_rect(focus.rect, left), left, Stub::End, &MiniNode::default());
        }
    }
    for (n, e) in placed.iter().enumerate() {
        let id = e.entry.id;
        let label = name(proj, id);
        let wid = egui::Id::unique(("mfc", e.entry.key.up, e.entry.key.path.clone(), e.role, id.0));
        let resp = mini_pill(ui, &t, e.rect, &label, e.role == 0, id == cid, wid);
        let spoken = tr_args("Composition: {}", &[&label]);
        crate::a11y::list_item(&resp, &spoken, e.role == 0, n + 1, placed.len());
        if e.role == 0 {
            // The keyboard focus follows the selected comp; the pill comes into view when the
            // focus or the shown levels change (not every frame: manual scrolling stays).
            ui.ctx().data_mut(|d| d.insert_temp(mini_focus_slot(), wid));
            // A dialog opened over it (Precompose) keeps its own text field's focus.
            if !resp.has_focus() && !modal_open(app) {
                resp.request_focus();
            }
            if reveal {
                resp.scroll_to_me_animation(None, egui::style::ScrollAnimation::none());
            }
        }
        if named.insert(id.0) {
            autos.push((format!("flowchart.mini.{}", id.0), e.rect, label.clone()));
        }
        autos.push(match e.role {
            0 => ("flowchart.mini.focus".into(), e.rect, label.clone()),
            _ => (e.entry.key.automation_id(), e.rect, label.clone()),
        });
        let mut toggled = false;
        if let Some((s, kind)) = e.stub() {
            let (hit, auto) = mini_stub(ui, &t, s, e.entry.key.up, kind, &e.entry.key);
            autos.extend(auto);
            if hit {
                click.toggle = Some(e.entry.key.clone());
                toggled = true;
            }
        }
        if resp.clicked() && !toggled {
            if e.role == 0 && id == cid {
                click.close = true;
            } else {
                click.open = Some(id);
            }
        }
    }
    (click, autos)
}

/// Composition Mini-Flowchart (Tab): the focused comp (the active one at first) in the centre, the
/// comps that use it on the left and the comps it uses on the right, each expandable one more
/// level from the stub at its outer side; the arrows move the focus (the camera stays on it), a
/// click opens a comp.
pub fn mini_flowchart(app: &mut EffectcraftApp, ctx: &egui::Context) {
    let Some(at) = app.ui.mini_flowchart else { return };
    let Some(cid) = mini_comp(app, ctx) else { return };
    let t = app.tokens;
    let proj = app.session.project.clone();
    let l = mini_layout(&proj, cid, &app.ui.mini_flow);
    let came = mini_came_from(app, &proj, cid, l.focus);
    let below = app.ui.mini_flow.below;
    let tallest = l.ups.iter().chain(l.downs.iter()).map(Vec::len).max().unwrap_or(1).max(1);
    // Rows can grow without a column being added (a branch expanded into an existing column).
    let shape = Some((l.focus.0, l.ups.len(), l.downs.len(), tallest));
    let reveal = app.ui.mini_flow.revealed != shape;
    app.ui.mini_flow.revealed = shape;
    let screen = ctx.content_rect();
    let n_cols = l.ups.len() + 1 + l.downs.len();
    let empty = l.ups.is_empty() && l.downs.is_empty();
    let pad = 2.0 * (MINI_STUB_GAP + MINI_STUB_W);
    let size = vec2(n_cols as f32 * MINI_COL_W + (n_cols - 1) as f32 * MINI_GAP + pad, tallest as f32 * MINI_ROW + if empty { 17.0 } else { 4.0 });
    // The "camera" is locked on the focused comp, as in After Effects: it stays at `at` and the
    // flowchart is redrawn around it as the arrows move the focus (no animation).
    let (pivot, pos) = if below {
        (Align2::RIGHT_TOP, pos2(at[0], at[1]))
    } else {
        let f = l.focus_offset();
        let (x, y) = (MINI_MARGIN + size.x / 2.0 + f.x, MINI_MARGIN + size.y / 2.0 + f.y);
        (Align2::LEFT_TOP, pos2(at[0] - x, at[1] - y))
    };
    let mut result = (MiniClick::default(), Vec::new());
    let modal = modal_open(app);
    let area = egui::Area::new(egui::Id::unique("mini-flowchart")).order(egui::Order::Foreground).constrain(true).pivot(pivot).fixed_pos(pos).show(ctx, |ui| {
        // A modal dialog blocks the flowchart as it blocks the app: its pills take neither the
        // keyboard focus nor clicks until the dialog closes.
        if modal {
            ui.disable();
        }
        egui::Frame::popup(ui.style()).fill(t.panel_bg).inner_margin(egui::Margin::same(7)).show(ui, |ui| {
            // The popup grows with every expanded level (up to the screen): the scroll area
            // asks for the whole flowchart rather than the size it had when it opened.
            let (max_w, max_h) = ((screen.width() - 60.0).max(200.0), (screen.height() - 60.0).max(100.0));
            egui::ScrollArea::both().max_width(max_w).max_height(max_h).min_scrolled_width(size.x.min(max_w)).min_scrolled_height(size.y.min(max_h)).show(
                ui,
                |ui| {
                    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
                    let placed = mini_place(&l, rect);
                    mini_links(app, ui.painter(), &placed, came);
                    result = mini_nodes(ui, app, &proj, cid, &l, &placed, reveal);
                    result.1.push(("flowchart.mini.view".into(), ui.clip_rect(), tr("Composition Mini-Flowchart").to_owned()));
                    if empty {
                        ui.painter().text(
                            pos2(rect.center().x, rect.max.y - 2.0),
                            Align2::CENTER_BOTTOM,
                            tr("No nested compositions"),
                            Tokens::ui(MINI_TEXT),
                            t.text_faint,
                        );
                    }
                },
            );
        });
    });
    let (click, autos) = result;
    for (id, r, label) in &autos {
        app.auto.add(id, *r, label);
    }
    let outside = crate::widgets::pressed_outside(ctx, &area.response);
    if let Some(key) = click.toggle {
        mini_toggle(&mut app.ui.mini_flow, &key);
    }
    if let Some(id) = click.open {
        close_mini(app, ctx);
        app.session.open_comp(id);
    } else if click.close || outside {
        close_mini(app, ctx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use effectcraft_engine::Session;

    #[test]
    fn flow_chain_and_precompose_dialog_params() {
        let mut s = Session::default();
        s.execute("comp.new", json!({"name": "Main", "width": 200, "height": 100, "frameRate": 25, "duration": 2})).unwrap();
        let main = s.active_comp_id().unwrap();
        let l = s.execute("layer.newSolid", json!({"color": "#ff0000"})).unwrap()["layer"].as_u64().unwrap();
        let r = s.execute("layer.precompose", json!({"layers": [l], "name": "Mid", "open": true})).unwrap();
        let mid = ItemId(r["comp"].as_u64().unwrap());
        let l2 = s.project.comp(mid).unwrap().layers[0].id.0;
        let r = s.execute("layer.precompose", json!({"layers": [l2], "name": "Inner", "open": true})).unwrap();
        let inner = ItemId(r["comp"].as_u64().unwrap());
        assert_eq!(upstream(&s.project, inner), vec![mid]);
        assert_eq!(downstream(&s.project, main), vec![mid]);
        assert_eq!(chain(&s.project, inner, &s.state.open_comps), vec![main, mid, inner]);
        assert_eq!(chain(&s.project, main, &[]), vec![main]);

        let mut app = EffectcraftApp::new(s);
        app.session.open_comp(main);
        let top = app.session.active_comp().unwrap().layers[0].id.0;
        app.session.execute("layer.select", json!({"layers": [top]})).unwrap();
        open(&mut app, &json!({})).unwrap();
        assert_eq!(app.dialog, Some(Dialog::Precompose));
        let d = &mut app.dialog_state.precompose;
        assert!(d.can_leave);
        d.leave = true;
        d.adjust = true;
        let p = draft_params(d);
        assert_eq!(p["mode"], "leave");
        assert_eq!(p["adjustDuration"], false);
        d.leave = false;
        assert_eq!(draft_params(d)["mode"], "move");
        assert_eq!(draft_params(d)["adjustDuration"], true);
    }
}
