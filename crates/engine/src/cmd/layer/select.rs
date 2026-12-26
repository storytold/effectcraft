use super::{EngineError, LayerId, Result, Session, Value, b_p, comp_id, json};
use crate::cmd::resolve_layers_skipping;
use effectcraft_project::Comp;

pub(super) fn select(s: &mut Session, p: &Value) -> Result<Value> {
    let cid = comp_id(s, p)?;
    let comp = s.project.comp(cid).ok_or(EngineError::NoComp)?;
    let ids: Vec<LayerId> = match p.get("layers").or(p.get("layer")) {
        Some(v) => resolve_layers_skipping(comp, v)?,
        None => vec![],
    };
    let add = b_p(p, "add").unwrap_or(false);
    let toggle = b_p(p, "toggle").unwrap_or(false);
    // The script `selected` setter changes one layer only and leaves the selected property rows alone.
    let keep_properties = b_p(p, "keepProperties").unwrap_or(false);
    if (toggle || add) && ids.is_empty() {
        // Nothing named to add or toggle (a box released over keyframes only): the selection,
        // property rows included, stays as it is.
    } else if toggle || add {
        let mut next = s.state.selected_layers.clone();
        for id in ids {
            match next.iter().position(|l| *l == id) {
                Some(i) if toggle => {
                    next.remove(i);
                }
                Some(_) => {}
                None => next.push(id),
            }
        }
        if keep_properties {
            // Rows, keyframes and mask points of a layer the toggle deselects still go with it.
            s.state.selected_props.retain(|(l, _)| next.contains(l));
            s.state.selected_keys.retain(|k| next.contains(&k.layer));
            s.state.selected_vertices.retain(|v| next.contains(&v.layer));
            s.state.selected_layers = next;
        } else {
            select_layers(&mut s.state, next);
        }
    } else {
        select_only(&mut s.state, ids);
    }
    Ok(json!(s.state.selected_layers.iter().map(|l| l.0).collect::<Vec<_>>()))
}

/// Make `ids` the whole layer selection, as a plain click on them does: no property or keyframe
/// stays selected, and mask vertices stay selected only on layers that are still selected.
pub(crate) fn select_only(st: &mut crate::EditorState, ids: Vec<LayerId>) {
    st.selected_layers = ids;
    st.selected_props.clear();
    st.selected_keys.clear();
    let keep = st.selected_layers.clone();
    st.selected_vertices.retain(|v| keep.contains(&v.layer));
}

/// Make `ids` the layer selection. When that selects other layers than before, no property row
/// stays selected: one left behind would take the next Delete or Cut instead of the layers selected
/// since. Mask points go with the rows of their layer, and with their layer.
pub(crate) fn set_layers(st: &mut crate::EditorState, ids: Vec<LayerId>) {
    let same = ids.len() == st.selected_layers.len() && ids.iter().all(|id| st.selected_layers.contains(id));
    if same {
        st.selected_layers = ids;
    } else {
        select_layers(st, ids);
    }
}

/// Make `ids` the layer selection and drop the selected property rows even when the set is the
/// same: selecting a row also selects its layer, so after the commands that select layers (Select
/// All, Select Next/Previous, `layer.select` with `add` or `toggle`) the row would still take
/// the next Delete or Cut from the layers just selected. A layer that leaves the selection takes
/// its keyframes along, for the same reason.
pub(crate) fn select_layers(st: &mut crate::EditorState, ids: Vec<LayerId>) {
    let rows = std::mem::take(&mut st.selected_props);
    st.selected_vertices.retain(|v| ids.contains(&v.layer) && !rows.iter().any(|(l, _)| *l == v.layer));
    let before = std::mem::replace(&mut st.selected_layers, ids);
    st.selected_keys.retain(|k| st.selected_layers.contains(&k.layer) || !before.contains(&k.layer));
}

// Return the existing anchor and the next selectable index (not the boundary fallback).
fn layer_step(comp: &Comp, selected: &[LayerId], add: bool, dir: i64) -> (Option<(usize, LayerId)>, Option<usize>) {
    let position = crate::doc_state::layer_positions(comp, if add { selected.len() } else { 1 });
    let mut placed = selected.iter().filter_map(|id| position(*id).map(|i| (i, *id)));
    // A plain step goes on from the first selected layer. Extending grows the end it steps from:
    // the lowest selected layer going down, the topmost going up.
    let from = match (add, dir > 0) {
        (false, _) => placed.next(),
        (true, true) => placed.max_by_key(|(i, _)| *i),
        (true, false) => placed.min_by_key(|(i, _)| *i),
    };
    let cur = from.map(|(i, _)| i);
    let n = comp.layers.len() as i64;
    // The next layer that can be selected (locked and hidden shy layers are stepped over); at
    // the end of the stack the selection stays.
    let start = match cur {
        Some(i) => i as i64 + dir,
        None if dir > 0 => 0,
        None => n - 1,
    };
    let next = std::iter::successors(Some(start), |i| Some(i + dir))
        .take_while(|i| (0..n).contains(i))
        .find(|i| crate::cmd::selectable(comp, &comp.layers[*i as usize]))
        .map(|i| i as usize);
    (from, next)
}

impl Session {
    /// Whether stepping the layer selection in this direction reaches a selectable layer.
    pub fn has_layer_step_target(&self, forward: bool, extend: bool) -> bool {
        let dir = if forward { 1 } else { -1 };
        self.active_comp().is_some_and(|c| layer_step(c, &self.state.selected_layers, extend, dir).1.is_some())
    }
}

pub(super) fn select_step(s: &mut Session, p: &Value, dir: i64) -> Result<Value> {
    let comp = s.active_comp().ok_or(EngineError::NoComp)?;
    if comp.layers.is_empty() {
        return Ok(Value::Null);
    }
    let add = b_p(p, "add").unwrap_or(false);
    let (from, next) = layer_step(comp, &s.state.selected_layers, add, dir);
    let Some(i) = next.or(from.map(|(i, _)| i)) else { return Ok(Value::Null) };
    let id = comp.layers[i].id;
    if add {
        if s.state.selected_layers.contains(&id) {
            let same = s.state.selected_layers.clone();
            select_layers(&mut s.state, same);
        } else {
            // Next to the layer it extends from (after it going down, before it going up), so a
            // range grown from one layer stays in stack order, top first, as a Shift-click range
            // is; the order Ctrl/Cmd-clicks picked elsewhere in the selection is kept.
            let k = from.and_then(|(_, f)| s.state.selected_layers.iter().position(|l| *l == f));
            let at = k.map_or(0, |k| if dir > 0 { k + 1 } else { k });
            let mut grown = s.state.selected_layers.clone();
            grown.insert(at, id);
            select_layers(&mut s.state, grown);
        }
    } else {
        select_layers(&mut s.state, vec![id]);
    }
    Ok(json!(id.0))
}

pub(super) fn select_next(s: &mut Session, p: &Value) -> Result<Value> {
    select_step(s, p, 1)
}

pub(super) fn select_prev(s: &mut Session, p: &Value) -> Result<Value> {
    select_step(s, p, -1)
}
