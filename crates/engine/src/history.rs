//! Branching undo history (the History panel; better than After Effects, whose undo is a
//! straight line).
//!
//! [`History`] keeps After Effects' linear model as its working line — `undo` (the states
//! before each step, oldest first) and `redo` (undone states, next first) — and adds
//! **branches**: when you undo and then do something new, the undone states are not thrown
//! away but kept as a [`Branch`] hanging off the state they grew from. [`History::tree`] lists
//! every state as a tree and [`Session::goto_history`] jumps to any of them, on any branch: the
//! path to the target becomes the working line, and the line you left becomes a branch.
//!
//! States are whole-project snapshots (`Arc<Project>`). Each state has an id ([`HistoryNode::id`])
//! that no other state of the session ever has, and that it keeps across undo, redo, jumps and
//! helper metadata upgrades.
//! The id is a number from a session-wide counter, not the snapshot's address: an address is
//! handed to the next snapshot once the history lets go of the old one, an id never is.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use effectcraft_project::Project;
use serde::Serialize;

use crate::Session;

/// Label of the oldest state in the history (the project as opened, or the oldest state kept).
pub const ROOT_LABEL: &str = "Original";

/// Undo history of whole-project snapshots.
#[derive(Clone, Default)]
pub struct History {
    /// The states before each step on the working line, oldest first: (step label, state).
    pub undo: Vec<(String, Arc<Project>)>,
    /// Undone steps, the next one last: (step label, the state it leads to).
    pub redo: Vec<(String, Arc<Project>)>,
    /// Key of the last merged step: a continuous gesture with the same key folds into one step.
    pub merge_key: Option<String>,
    /// Alternative futures kept when a new step was made after undoing.
    pub branches: Vec<Branch>,
    /// Open `engine.batch` calls. While a batch runs its steps record without trimming: the
    /// state before the batch is the anchor the batch folds its steps onto, and the undo limit
    /// must not trim it away first (a batch larger than the limit would otherwise stay separate
    /// steps). The batch trims once, when it closes.
    pub batch_depth: u32,
    /// Id of the current state, which the history does not store (it is the session's project).
    /// It becomes the id of the step the current state turns into, and the state moved to takes
    /// its own id from here. A fresh history starts with id 0, which no other state ever gets.
    pub current_id: u64,
    /// The ids of the states held, shared by every copy of the history so that a copy kept for
    /// a rollback never hands out an id again.
    pub(crate) ids: Arc<Mutex<StateIds>>,
    // Only metadata upgrades preserve saved-state equivalence across allocations.
    pub(crate) upgraded: HashMap<usize, UpgradedState>,
}

#[derive(Clone)]
pub(crate) struct UpgradedState {
    // Weak references prevent address reuse without retaining the project contents.
    snapshot: Weak<Project>,
    original: Weak<Project>,
}

/// The ids of a session's states: a counter and the id of every snapshot the history holds.
#[derive(Default)]
pub(crate) struct StateIds {
    /// Ids handed out so far; the next one is this plus one, so 0 is never handed out.
    issued: u64,
    /// The id of each held snapshot by its address, with a weak handle to the snapshot. The handle
    /// keeps the allocation, so the address cannot name another snapshot while the entry exists;
    /// an entry whose snapshot is gone is dropped (and the address may then be reused).
    held: HashMap<usize, (Weak<Project>, u64)>,
}

impl StateIds {
    /// A new id, one no state has had. The counter stops at its end rather than wrapping.
    fn issue(&mut self) -> u64 {
        self.issued = self.issued.saturating_add(1);
        self.issued
    }

    /// The id of a held snapshot: its own, or a new one when it has none yet.
    fn id_of(&mut self, p: &Arc<Project>) -> u64 {
        if let Some((_, id)) = self.held.get(&key(p)) {
            return *id;
        }
        let id = self.issue();
        self.insert(p, id);
        id
    }

    /// Remember `id` for the snapshot unless it already has one.
    fn register(&mut self, p: &Arc<Project>, id: u64) {
        if !self.held.contains_key(&key(p)) {
            self.insert(p, id);
        }
    }

    fn insert(&mut self, p: &Arc<Project>, id: u64) {
        // Snapshots nothing holds any more: their ids are never given again, their entries go.
        self.held.retain(|_, (w, _)| w.strong_count() > 0);
        self.held.insert(key(p), (Arc::downgrade(p), id));
    }
}

/// A line of states that grows from another state of the history.
#[derive(Clone)]
pub struct Branch {
    /// The state the branch grows from.
    pub parent: Arc<Project>,
    /// The branch's states in order: (label of the step that made it, state).
    pub steps: Vec<(String, Arc<Project>)>,
}

/// One state of the history tree (`edit.history.list`).
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryNode {
    /// Position in the listing (depth-first, the working line's continuation first).
    pub index: usize,
    /// Id of the state (`s` and hexadecimal digits): never given to another state of the
    /// session, and kept across undo, redo and jumps.
    pub id: String,
    /// The step that made this state ([`ROOT_LABEL`] for the oldest).
    pub label: String,
    /// Index of the state it was made from.
    pub parent: Option<usize>,
    /// Branch nesting (0 = the working line).
    pub depth: usize,
    /// The current state.
    pub current: bool,
    /// On the working line (Undo / Redo walk it).
    pub line: bool,
    /// On the working line after the current state (Redo reaches it).
    pub future: bool,
}

fn key(p: &Arc<Project>) -> usize {
    Arc::as_ptr(p) as usize
}

/// The text of a state's id, as `edit.history.list` writes it.
pub fn state_id(id: u64) -> String {
    format!("s{id:x}")
}

/// The whole tree as an arena (internal).
struct Arena {
    label: Vec<String>,
    state: Vec<Arc<Project>>,
    /// The id of each state.
    id: Vec<u64>,
    parent: Vec<Option<usize>>,
    children: Vec<Vec<usize>>,
    /// Index of each working-line state, oldest first, and the current state's position in it.
    line: Vec<usize>,
    current: usize,
}

impl Arena {
    fn build(h: &History, current: &Arc<Project>) -> Arena {
        let mut a = Arena { label: vec![], state: vec![], id: vec![], parent: vec![], children: vec![], line: vec![], current: 0 };
        let add = |a: &mut Arena, label: String, st: Arc<Project>, parent: Option<usize>| {
            let i = a.state.len();
            a.label.push(label);
            a.state.push(st);
            a.parent.push(parent);
            a.children.push(vec![]);
            if let Some(p) = parent {
                a.children[p].push(i);
            }
            i
        };
        // The working line: undo states, the current state, then the redo states.
        let mut prev: Option<usize> = None;
        let mut next_label = ROOT_LABEL.to_string();
        for (label, st) in &h.undo {
            let i = add(&mut a, std::mem::take(&mut next_label), st.clone(), prev);
            a.line.push(i);
            prev = Some(i);
            next_label = label.clone();
        }
        let cur = add(&mut a, next_label, current.clone(), prev);
        a.line.push(cur);
        a.current = cur;
        prev = Some(cur);
        for (label, st) in h.redo.iter().rev() {
            let i = add(&mut a, label.clone(), st.clone(), prev);
            a.line.push(i);
            prev = Some(i);
        }
        // Branches, attached to whichever state they grow from (branches of branches need the
        // parent branch first, hence the passes). Orphans (their state was dropped) are skipped.
        let mut index: HashMap<usize, usize> = a.state.iter().enumerate().map(|(i, s)| (key(s), i)).collect();
        let mut pending: Vec<&Branch> = h.branches.iter().collect();
        loop {
            let before = pending.len();
            pending.retain(|b| {
                let Some(&p) = index.get(&key(&b.parent)) else { return true };
                let mut prev = p;
                for (label, st) in &b.steps {
                    if index.contains_key(&key(st)) {
                        // Already in the tree (shared state): continue from it.
                        prev = index[&key(st)];
                        continue;
                    }
                    let i = add(&mut a, label.clone(), st.clone(), Some(prev));
                    index.insert(key(st), i);
                    prev = i;
                }
                false
            });
            if pending.is_empty() || pending.len() == before {
                break;
            }
        }
        // The current state carries its own id; every other state has the one it was given.
        let mut ids = h.ids();
        let cur = a.current;
        a.id = a.state.iter().enumerate().map(|(i, st)| if i == cur { h.current_id } else { ids.id_of(st) }).collect();
        a
    }

    fn on_line(&self) -> Vec<bool> {
        let mut v = vec![false; self.state.len()];
        for &i in &self.line {
            v[i] = true;
        }
        v
    }

    /// Depth-first listing: the working line's child first, then branches in creation order.
    fn listing(&self) -> Vec<HistoryNode> {
        let on_line = self.on_line();
        let pos_in_line: HashMap<usize, usize> = self.line.iter().enumerate().map(|(k, &i)| (i, k)).collect();
        let cur_pos = pos_in_line[&self.current];
        let mut out: Vec<HistoryNode> = vec![];
        let mut order: HashMap<usize, usize> = HashMap::new();
        // (node, depth)
        let mut stack: Vec<(usize, usize)> = vec![(self.line[0], 0)];
        while let Some((n, depth)) = stack.pop() {
            order.insert(n, out.len());
            let line = on_line[n];
            out.push(HistoryNode {
                index: out.len(),
                id: state_id(self.id[n]),
                label: self.label[n].clone(),
                parent: self.parent[n].and_then(|p| order.get(&p).copied()),
                depth,
                current: n == self.current,
                line,
                future: line && pos_in_line[&n] > cur_pos,
            });
            // Push in reverse so the first child pops first; the line child continues at the
            // same depth, branch children one deeper; a branch's own continuation (its first
            // child) stays at the branch's depth.
            for (k, &c) in self.children[n].iter().enumerate().rev() {
                let cont = if line { on_line[c] } else { k == 0 };
                stack.push((c, if cont { depth } else { depth + 1 }));
            }
        }
        out
    }
}

impl History {
    fn identity(&self, project: &Arc<Project>) -> usize {
        self.upgraded.get(&key(project)).map_or_else(|| key(project), |state| state.original.as_ptr() as usize)
    }

    /// Whether two project snapshots represent the same history state, including helper upgrades.
    pub fn same_state(&self, a: &Arc<Project>, b: &Arc<Project>) -> bool {
        self.identity(a) == self.identity(b)
    }

    /// Replace the storage of a history state after a helper upgrade, preserving its identity.
    pub(crate) fn preserve_upgraded_state(&mut self, before: &Arc<Project>, after: &Arc<Project>) {
        self.upgraded.retain(|_, state| state.snapshot.strong_count() > 0);
        let original = self.upgraded.get(&key(before)).map_or_else(|| Arc::downgrade(before), |state| state.original.clone());
        self.upgraded.insert(key(after), UpgradedState { snapshot: Arc::downgrade(after), original });
        self.retarget_branches(before, after);
    }

    /// Branches attach by allocation, even when a view change keeps the same history id.
    pub(crate) fn retarget_branches(&mut self, before: &Arc<Project>, after: &Arc<Project>) {
        for branch in &mut self.branches {
            if Arc::ptr_eq(&branch.parent, before) {
                branch.parent = after.clone();
            }
        }
    }

    /// Restore the history before a script group trimmed its starting step. Keep the equivalent
    /// snapshots created by helper registrations inside the group.
    pub fn restore_before_group(&mut self, prior: &Self) {
        let upgrades = std::mem::take(&mut self.upgraded);
        *self = prior.clone();
        self.upgraded.extend(upgrades);
    }

    fn ids(&self) -> MutexGuard<'_, StateIds> {
        self.ids.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The id of a state the history holds (a new one when it has none yet).
    pub fn id_of(&self, p: &Arc<Project>) -> u64 {
        self.ids().id_of(p)
    }

    /// Note the id of a state the history holds, unless it has one.
    pub fn register(&self, p: &Arc<Project>, id: u64) {
        self.ids().register(p, id);
    }

    /// A state the history is about to hold, as it was the current one: it keeps the id the
    /// current state has, and the state that takes its place as current gets a new id.
    pub fn archive_current(&mut self, state: &Arc<Project>) {
        let id = self.current_id;
        let mut ids = self.ids.lock().unwrap_or_else(PoisonError::into_inner);
        ids.register(state, id);
        self.current_id = ids.issue();
    }

    /// The current state changed in place without a step of its own (an edit folded into the
    /// previous one by its merge key): it is a new state, so it gets an id no caller can hold.
    pub fn renew_current(&mut self) {
        let id = self.ids().issue();
        self.current_id = id;
    }

    /// Record a new step made from `before`: the redo line (if any) is kept as a branch.
    pub fn record(&mut self, label: &str, before: Arc<Project>, levels: usize) {
        self.archive_current(&before);
        self.abandon_redo(&before);
        self.undo.push((label.to_string(), before.clone()));
        self.merge_key = None;
        // An open batch keeps every step it records: its pre-state is the fold anchor, and
        // trimming here could drop it before the batch closes (see `batch_depth`).
        if self.batch_depth == 0 {
            self.trim(levels, &before);
        }
    }

    /// Record a step made from `current`, the session's project, which the caller keeps editing in
    /// place afterwards (an analysis that writes results as they come). The state archived keeps
    /// the allocation it had, and `current` becomes a copy: two states with ids of their own never
    /// share a snapshot, because the ids are told apart by the snapshot's address.
    pub fn record_current(&mut self, label: &str, current: &mut Arc<Project>, levels: usize) {
        let fresh = Arc::new(Project::clone(current));
        let before = std::mem::replace(current, fresh);
        self.record(label, before, levels);
    }

    /// Keep the undone states as a branch growing from `from` (the state a new step starts from).
    pub fn abandon_redo(&mut self, from: &Arc<Project>) {
        if self.redo.is_empty() {
            return;
        }
        let steps: Vec<(String, Arc<Project>)> = self.redo.drain(..).rev().collect();
        self.branches.push(Branch { parent: from.clone(), steps });
    }

    /// Apply the undo-levels limit: keep the nearest past and future states on the working
    /// line, drop branches whose parents were removed, and bound branch states separately.
    pub fn trim(&mut self, levels: usize, current: &Arc<Project>) {
        let levels = levels.max(1);
        if self.undo.len() > levels {
            let extra = self.undo.len() - levels;
            self.undo.drain(..extra);
        }
        if self.redo.len() > levels {
            // The next redo is last: discard the farthest future states first.
            let extra = self.redo.len() - levels;
            self.redo.drain(..extra);
        }
        // Orphans from truncated line states must not consume the reachable branch budget.
        self.prune(current);
        while self.branch_states() > levels && !self.branches.is_empty() {
            self.branches.remove(0);
            // Removing a parent branch also removes its descendants before counting again.
            self.prune(current);
        }
    }

    /// Drop branches whose parent state is no longer in the history (`current` = the current
    /// state, which the history doesn't store).
    pub fn prune(&mut self, current: &Arc<Project>) {
        if self.branches.is_empty() {
            return;
        }
        let mut live: std::collections::HashSet<usize> = self.undo.iter().chain(self.redo.iter()).map(|(_, p)| key(p)).collect();
        live.insert(key(current));
        let mut keep = vec![false; self.branches.len()];
        loop {
            let mut changed = false;
            for (i, b) in self.branches.iter().enumerate() {
                if !keep[i] && live.contains(&key(&b.parent)) {
                    keep[i] = true;
                    live.extend(b.steps.iter().map(|(_, p)| key(p)));
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        let mut k = keep.into_iter();
        self.branches.retain(|_| k.next().unwrap_or(false));
    }

    /// Every state held (all but the current one): the undo and redo steps and the branches.
    pub(crate) fn states(&self) -> impl Iterator<Item = &Arc<Project>> {
        let branches = self.branches.iter().flat_map(|b| &b.steps);
        self.undo.iter().chain(&self.redo).chain(branches).map(|(_, p)| p)
    }

    /// Drop every state but the current one (Edit ▸ Purge ▸ Undo). The current state keeps its id,
    /// and no id handed out so far is ever handed out again. An open `engine.batch` stays open
    /// (`batch_depth` is kept): clearing must not silently end the batch's transaction.
    pub fn clear(&mut self) {
        *self = History { current_id: self.current_id, batch_depth: self.batch_depth, ids: self.ids.clone(), ..History::default() };
    }

    /// Start over for another project (New / Open Project): [`History::clear`], and the project
    /// that is current now is a new state with an id of its own.
    pub fn restart(&mut self) {
        self.clear();
        self.renew_current();
    }

    /// The history as a tree, given the current state.
    pub fn tree(&self, current: &Arc<Project>) -> Vec<HistoryNode> {
        Arena::build(self, current).listing()
    }

    /// Number of states on branches (not on the working line).
    pub fn branch_states(&self) -> usize {
        self.branches.iter().map(|b| b.steps.len()).sum()
    }
}

impl Session {
    /// The undo history as a tree (the History panel, `edit.history.list`).
    pub fn history_tree(&self) -> Vec<HistoryNode> {
        self.history.tree(&self.project)
    }

    /// The id of the current state, as `edit.history.list` writes it.
    pub fn current_state_id(&self) -> String {
        state_id(self.history.current_id)
    }

    /// Jump to any state of the history (`id` from [`HistoryNode::id`]), including states on
    /// other branches: the path to it becomes the working line (its undone continuation the
    /// redo line), and the line left behind is kept as a branch. Returns false for an unknown
    /// id.
    pub fn goto_history(&mut self, id: &str) -> bool {
        let a = Arena::build(&self.history, &self.project);
        let Some(target) = a.id.iter().position(|&i| state_id(i) == id) else { return false };
        if target == a.current {
            return true;
        }
        let on_line = a.on_line();
        // Path root → target.
        let mut path = vec![target];
        while let Some(p) = a.parent[*path.last().unwrap_or(&target)] {
            path.push(p);
        }
        path.reverse();
        // Across branches, the same UID can name different masks on either side. Keep only
        // pending reveals whose masks also existed at the shared ancestor.
        let mut common = a.current;
        while !path.contains(&common) {
            let Some(parent) = a.parent.get(common).copied().flatten() else { break };
            common = parent;
        }
        // The same goes for the layer ids of cameras picked in a 3D View menu.
        if let Some(project) = a.state.get(common) {
            self.retain_mask_targets_in(project);
            self.retain_camera_picks_in(project);
        }
        // Continue past the target: the working line where it runs on, else each branch's own
        // continuation (its first child).
        let mut new_line = path.clone();
        let mut n = target;
        loop {
            let kids = &a.children[n];
            let next = if on_line[n] { kids.iter().copied().find(|&c| on_line[c]) } else { kids.first().copied() };
            match next {
                Some(c) => {
                    new_line.push(c);
                    n = c;
                }
                None => break,
            }
        }
        let mut in_new = vec![false; a.state.len()];
        for &i in &new_line {
            in_new[i] = true;
        }
        // Every state off the new line goes into branches: a chain per first child, the other
        // children starting branches of their own.
        /// Adds to `out` one [`Branch`] for the off-line subtree at `start`: it follows the first
        /// child that is not on the new history line, and records every other such child as a further
        /// branch from the state it forked at (`parent`).
        fn chain(a: &Arena, start: usize, parent: usize, in_new: &[bool], out: &mut Vec<Branch>) {
            let mut steps = vec![];
            let mut n = start;
            let mut extra: Vec<(usize, usize)> = vec![];
            loop {
                steps.push((a.label[n].clone(), a.state[n].clone()));
                let kids: Vec<usize> = a.children[n].iter().copied().filter(|&c| !in_new[c]).collect();
                let Some((&first, rest)) = kids.split_first() else { break };
                extra.extend(rest.iter().map(|&c| (c, n)));
                n = first;
            }
            out.push(Branch { parent: a.state[parent].clone(), steps });
            for (c, p) in extra {
                chain(a, c, p, in_new, out);
            }
        }
        let mut branches = vec![];
        for &n in &new_line {
            for &c in &a.children[n] {
                if !in_new[c] {
                    chain(&a, c, n, &in_new, &mut branches);
                }
            }
        }
        let k = new_line.iter().position(|&i| i == target).unwrap_or(0);
        let undo: Vec<(String, Arc<Project>)> = (0..k).map(|i| (a.label[new_line[i + 1]].clone(), a.state[new_line[i]].clone())).collect();
        let redo: Vec<(String, Arc<Project>)> = new_line[k + 1..].iter().rev().map(|&i| (a.label[i].clone(), a.state[i].clone())).collect();
        let edited = crate::commands::text_edit::active_editor_snapshot(self);
        let probe = crate::commands::kept_crypto_probe(self);
        let cur = std::mem::replace(&mut self.project, a.state[target].clone());
        // The state left is held by the history now, under the id it had as the current one.
        self.history.register(&cur, self.history.current_id);
        self.history.current_id = a.id[target];
        self.history.undo = undo;
        self.history.redo = redo;
        self.history.branches = branches;
        // Carrying resolution over may retarget branches in the rebuilt tree.
        self.keep_view_settings(&cur);
        self.history.merge_key = None;
        self.sanitize_after_replacement(edited.as_ref());
        self.bump();
        crate::commands::keep_crypto_probe(self, probe, &cur);
        self.plugin_instances_stale();
        true
    }
}
