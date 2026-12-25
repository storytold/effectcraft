use super::{Comp, EngineError, ItemId, Layer, LayerId, Result, Session, Tick, Value};

/// Hand a frontend-only command to the UI ([`crate::Event::Frontend`]).
pub(crate) fn frontend(s: &mut Session, id: &str, p: &Value) -> Result<Value> {
    s.events.push(crate::Event::Frontend { command: id.to_string(), params: p.clone() });
    Ok(serde_json::json!({"frontend": id}))
}

/// Match path of a node (`transform/position`, `effects/#2/blurriness` style with `match#n`
/// occurrences) so it can be found again on another layer.
pub fn match_path_of(g: &effectcraft_project::PropGroup, uid: effectcraft_project::Uid) -> Option<String> {
    for c in &g.children {
        let nth = g.children.iter().take_while(|x| !std::ptr::eq(*x, c)).filter(|x| x.match_id() == c.match_id()).count() + 1;
        let seg = if nth == 1 { c.match_id().to_string() } else { format!("{}#{nth}", c.match_id()) };
        if c.uid() == uid {
            return Some(seg);
        }
        if let effectcraft_project::Node::Group(sub) = c
            && let Some(rest) = match_path_of(sub, uid)
        {
            return Some(format!("{seg}/{rest}"));
        }
    }
    None
}

/// Turn `effects/<match name>[#n]/<property>` (as [`match_path_of`] writes it) into a uid path on
/// `l`. Path parsing splits on `.`, which would cut a match name like `ec.control.slider` apart.
/// Any other path, or an effect that is not on the layer, comes back unchanged.
pub(crate) fn resolve_effect_path(l: &Layer, path: &str) -> String {
    let Some((seg, tail)) = path.strip_prefix("effects/").and_then(|r| r.split_once('/')) else { return path.to_string() };
    let (match_id, nth) = match seg.rsplit_once('#') {
        Some((m, n)) if !m.is_empty() => match n.parse::<usize>() {
            Ok(n) if n >= 1 => (m, n),
            _ => (seg, 1),
        },
        _ => (seg, 1),
    };
    match l.effects().and_then(|fx| fx.groups().filter(|g| g.match_id == match_id).nth(nth - 1)) {
        Some(g) => format!("effects/@{}/{tail}", g.uid),
        None => path.to_string(),
    }
}

/// Selected properties (leaves) of the active comp as (layer, uid); selected groups expand to
/// their properties.
pub(crate) fn selected_leaf_props(s: &Session) -> Vec<(LayerId, effectcraft_project::Uid)> {
    let Some(comp) = s.active_comp() else { return vec![] };
    let mut out = vec![];
    for (lid, uid) in &s.state.selected_props {
        let Some(l) = comp.layer(*lid) else { continue };
        if l.props.find(*uid).is_some() {
            out.push((*lid, *uid));
        } else if let Some(g) = l.props.find_group(*uid) {
            g.walk("", &mut |_, p| out.push((*lid, p.uid)));
        }
    }
    out
}

/// A popup's `[{value, label}]`, as `effect.list`, `prop.get` and `layer.tree` report it.
/// Engine/MCP popup values are zero-based; JSX exposes one-based values.
pub(crate) fn popup_options(options: &[String]) -> Value {
    serde_json::json!(options.iter().enumerate().map(|(value, label)| serde_json::json!({"value": value, "label": label})).collect::<Vec<_>>())
}

// ---------- params ----------

pub(crate) fn bad(cmd: &str, msg: impl Into<String>) -> EngineError {
    EngineError::BadParams { cmd: cmd.into(), msg: msg.into() }
}

pub(crate) fn str_p<'a>(p: &'a Value, k: &str) -> Option<&'a str> {
    p.get(k).and_then(Value::as_str)
}

pub(crate) fn f_p(p: &Value, k: &str) -> Option<f64> {
    p.get(k).and_then(Value::as_f64)
}

pub(crate) fn b_p(p: &Value, k: &str) -> Option<bool> {
    p.get(k).and_then(Value::as_bool)
}

pub(crate) fn merge_p(p: &Value) -> Option<&str> {
    str_p(p, "merge")
}

/// The largest whole number a double holds exactly together with its neighbours (2^53 - 1, as
/// `Number.MAX_SAFE_INTEGER`). 2^53 is also a double, but a decimal 2^53 + 1 parses to that same
/// double, so a decimal at or above 2^53 may be a different id than the one written.
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

/// A decimal-point number that is whole and at most [`MAX_SAFE_INTEGER`] in size.
fn safe_whole(v: &Value) -> Option<f64> {
    v.as_f64().filter(|x| x.fract() == 0.0 && x.abs() <= MAX_SAFE_INTEGER)
}

/// A JSON number as a `u64`: an integer (any size, exact), or a double with no fraction (`2.0`;
/// JSON has one number type, and many encoders write every number as a double) up to 2^53 - 1,
/// beyond which a double may already have rounded to a neighbouring number. `None` for a fraction,
/// a negative, a larger double, or anything that is not a number. A decimal is read as the double
/// nearest to what was written, so one that differs from a whole number only past a double's
/// precision (`2.00000000000000001`) reads as that whole number.
pub fn whole_u64(v: &Value) -> Option<u64> {
    v.as_u64().or_else(|| safe_whole(v).filter(|x| *x >= 0.0).map(|x| x as u64))
}

/// [`whole_u64`] for a signed key (doubles from -(2^53 - 1) to 2^53 - 1).
pub fn whole_i64(v: &Value) -> Option<i64> {
    v.as_i64().or_else(|| safe_whole(v).map(|x| x as i64))
}

/// What to add to the message for a value [`whole_u64`] / [`whole_i64`] (`signed`) refused: a
/// whole double past 2^53 - 1 reads as a whole number, so the message says why it is refused. Only
/// for a value the same number written without a decimal point would fit.
pub fn inexact_decimal_hint(v: &Value, signed: bool) -> &'static str {
    const TWO_63: f64 = 9_223_372_036_854_775_808.0;
    let fits = |x: f64| if signed { (-TWO_63..TWO_63).contains(&x) } else { (0.0..2.0 * TWO_63).contains(&x) };
    match v.as_f64() {
        Some(x) if v.is_f64() && x.fract() == 0.0 && x.abs() > MAX_SAFE_INTEGER && fits(x) => {
            " (a number with a decimal point is exact only up to 9007199254740991; write a larger one without it)"
        }
        _ => "",
    }
}

/// Key `k` of `p` as a count, index or id: `Ok(None)` when it is left out (or `null`), the number
/// for `2` and `2.0`, and invalid parameters for anything else (`2.5`, `-1`, `"2"`, `true`). The
/// error names the key; [`crate::Session::execute`] adds the command.
pub(crate) fn uint_p(p: &Value, k: &str) -> Result<Option<u64>> {
    uint_of(p.get(k), k)
}

/// [`uint_p`] for a value already looked up under key `k` (a key of a nested object).
pub(crate) fn uint_of(v: Option<&Value>, k: &str) -> Result<Option<u64>> {
    match v {
        None | Some(Value::Null) => Ok(None),
        Some(v) => whole_u64(v).map(Some).ok_or_else(|| bad("", format!("`{k}` is a whole number of 0 or more, not {v}{}", inexact_decimal_hint(v, false)))),
    }
}

/// [`uint_p`] for a key that may be negative (a frame offset, a step count backwards).
pub(crate) fn int_p(p: &Value, k: &str) -> Result<Option<i64>> {
    match p.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => whole_i64(v).map(Some).ok_or_else(|| bad("", format!("`{k}` is a whole number, not {v}{}", inexact_decimal_hint(v, true)))),
    }
}

/// A whole number read from key `k` that does not fit the type the command stores it in: refused,
/// not wrapped to a different number (`4294967296` as a `u32` would read as `0`).
pub(crate) fn fit<T: TryFrom<u64>>(n: u64, k: &str) -> Result<T> {
    T::try_from(n).map_err(|_| bad("", format!("`{k}` is too large: {n}")))
}

/// [`uint_p`] stored as `T` (`u32`, `usize`): `Ok(None)` when it is left out, invalid parameters for
/// a value `T` cannot hold ([`fit`]).
pub(crate) fn uint_fit<T: TryFrom<u64>>(p: &Value, k: &str) -> Result<Option<T>> {
    uint_p(p, k)?.map(|n| fit(n, k)).transpose()
}

/// `merge` (which every command takes) is text or left out; a number would read as no `merge`.
pub(crate) fn check_merge(cmd: &str, p: &Value) -> Result<()> {
    match p.get("merge") {
        None | Some(Value::Null | Value::String(_)) => Ok(()),
        Some(v) => Err(bad(cmd, format!("`merge` is text (a name that joins the steps into one), not {v}"))),
    }
}

/// `items`, else `item`: the first of the two that is not left out (or `null`), with its key.
pub(crate) fn given_items(p: &Value) -> Option<(&'static str, &Value)> {
    ["items", "item"].into_iter().find_map(|k| p.get(k).filter(|v| !v.is_null()).map(|v| (k, v)))
}

/// The entries of an `items` list of project item ids: each takes `2` and `2.0`; anything else
/// (`null` too) is refused rather than left out.
pub(crate) fn item_ids(a: &[Value]) -> Result<Vec<ItemId>> {
    a.iter().map(|e| uint_of(Some(e), "items")?.map(ItemId).ok_or_else(|| bad("", "`items` is a list of item ids, not null"))).collect()
}

/// Key `k` of `p` as one project item: an id (`2` or `2.0`) or a name. `Ok(None)` when it is left
/// out (or `null`), so the command's default applies; anything else is refused, as is a name no
/// item has. Whether an id names an item is for the caller to check.
pub(crate) fn item_p(s: &Session, p: &Value, k: &str) -> Result<Option<ItemId>> {
    match p.get(k) {
        Some(Value::String(name)) => s.project.find_by_name(name).map(|i| Some(i.id)).ok_or_else(|| bad("", format!("no item `{name}`"))),
        v => Ok(uint_of(v, k)?.map(ItemId)),
    }
}

/// `comp`: item id or name (an all-digit string that names no comp is taken as an id, as MCP
/// clients often send numbers as strings); default the active comp.
pub(crate) fn comp_id(s: &Session, p: &Value) -> Result<ItemId> {
    let missing = |v: &Value| EngineError::NoSuchComp(v.to_string());
    match p.get("comp") {
        Some(v @ Value::Number(n)) => n.as_u64().map(ItemId).filter(|id| s.project.comp(*id).is_some()).ok_or_else(|| missing(v)),
        Some(v @ Value::String(name)) => s
            .project
            .items
            .values()
            .find(|i| &i.name == name && i.as_comp().is_some())
            .map(|i| i.id)
            .or_else(|| digits_id(name).map(ItemId).filter(|id| s.project.comp(*id).is_some()))
            .ok_or_else(|| missing(v)),
        _ => s.active_comp_id().ok_or(EngineError::NoComp),
    }
}

/// An all-ASCII-digit string as a number (`"98"` -> 98); anything else (names, `#n`, signs) is `None`.
fn digits_id(s: &str) -> Option<u64> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

/// An id-only reference: `"@57"`, that is `@` and one or more ASCII digits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum IdRef {
    /// The digits fit a `u64`: the id (or uid) they spell.
    Id(u64),
    /// The digits are past `u64`: no item has such an id, so the reference names nothing.
    TooBig,
}

impl IdRef {
    /// The id this reference spells, `None` when it is past `u64` and so names nothing.
    pub(crate) fn uid(self) -> Option<u64> {
        match self {
            IdRef::Id(n) => Some(n),
            IdRef::TooBig => None,
        }
    }
}

/// The id-only reference `v` is, `None` when it is anything else: a bare number, `#n`, a name or
/// `@` with other text after it. A layer, effect, mask or text animator written this way names the
/// one with that id or uid and is never read as a place or a name, so a stale id is refused instead
/// of landing on another item. All digits past `u64` are still this form (`TooBig`): an explicit id
/// that names nothing is refused, never read as a name or as an omitted reference.
pub(crate) fn id_ref(v: &Value) -> Option<IdRef> {
    let digits = v.as_str()?.strip_prefix('@')?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(digits.parse().map_or(IdRef::TooBig, IdRef::Id))
}

/// Resolve a layer reference: `"@n"` (the layer with id `n`, never a place), id (number; else the
/// 1-based place it spells), `#n` (1-based place from the top), or name. An all-digit string that
/// names no layer is resolved as the number it spells.
pub(crate) fn resolve_layer(comp: &Comp, v: &Value) -> Option<LayerId> {
    if let Some(r) = id_ref(v) {
        return r.uid().and_then(|id| comp.layer(LayerId(id))).map(|l| l.id);
    }
    match v {
        Value::Number(n) => {
            let id = n.as_u64()?;
            if comp.layer(LayerId(id)).is_some() { Some(LayerId(id)) } else { comp.layers.get((id as usize).checked_sub(1)?).map(|l| l.id) }
        }
        Value::String(s) => {
            if let Some(i) = s.strip_prefix('#').and_then(|i| i.parse::<usize>().ok()) {
                return comp.layers.get(i.checked_sub(1)?).map(|l| l.id);
            }
            comp.layers.iter().find(|l| &l.name == s).map(|l| l.id).or_else(|| digits_id(s).and_then(|id| resolve_layer(comp, &Value::from(id))))
        }
        _ => None,
    }
}

/// The layers a `layers` array or a single `layer` reference names, for a command that skips
/// a reference naming no layer. An id-only `"@n"` that names none is refused, so a stale id never
/// turns into an empty (or shorter) list.
pub(crate) fn resolve_layers_skipping(comp: &Comp, v: &Value) -> Result<Vec<LayerId>> {
    let one = |v: &Value| match resolve_layer(comp, v) {
        Some(l) => Ok(Some(l)),
        None if id_ref(v).is_some() => Err(EngineError::Other(format!("no layer {v} (an \"@n\" reference must name the id of a layer of the comp)"))),
        None => Ok(None),
    };
    match v {
        Value::Array(a) => a.iter().filter_map(|v| one(v).transpose()).collect(),
        v => Ok(one(v)?.into_iter().collect()),
    }
}

/// `layer` param or the first selected layer.
pub(crate) fn layer_p(s: &Session, p: &Value, cmd: &str) -> Result<(ItemId, LayerId)> {
    let cid = comp_id(s, p)?;
    let comp = s.project.comp(cid).ok_or(EngineError::NoComp)?;
    if let Some(v) = p.get("layer") {
        return resolve_layer(comp, v).map(|l| (cid, l)).ok_or_else(|| bad(cmd, format!("no layer {v}")));
    }
    s.state
        .selected_layers
        .first()
        .copied()
        .filter(|l| comp.layer(*l).is_some())
        .map(|l| (cid, l))
        .ok_or_else(|| bad(cmd, "no `layer` given and no layer selected"))
}

/// `layers` param (array) or the selection.
pub(crate) fn layers_p(s: &Session, p: &Value) -> Result<(ItemId, Vec<LayerId>)> {
    layers_or(s, p, &s.state.selected_layers)
}

/// `layers` param (array), else `layer`, else those of `fallback` still in the comp.
pub(crate) fn layers_or(s: &Session, p: &Value, fallback: &[LayerId]) -> Result<(ItemId, Vec<LayerId>)> {
    let cid = comp_id(s, p)?;
    let comp = s.project.comp(cid).ok_or(EngineError::NoComp)?;
    // Explicit references that match no layer are an error (agents otherwise get a silent no-op).
    let resolve = |v: &Value| {
        resolve_layer(comp, v).ok_or_else(|| EngineError::Other(format!("no layer {v} (use a layer id, \"@id\", \"#n\" or a name from comp.info)")))
    };
    if let Some(Value::Array(a)) = p.get("layers") {
        return Ok((cid, a.iter().map(resolve).collect::<Result<_>>()?));
    }
    if let Some(v) = p.get("layer").filter(|v| !v.is_null()) {
        return Ok((cid, vec![resolve(v)?]));
    }
    let lookup = layer_lookup(comp, fallback.len());
    Ok((cid, fallback.iter().copied().filter(|l| lookup(*l).is_some()).collect()))
}

/// Avoid building an index for small selections or stacks. Like Comp::layer, keep the
/// first match even if a malformed stack contains duplicate ids.
fn layer_lookup<'a>(comp: &'a Comp, count: usize) -> impl Fn(LayerId) -> Option<&'a Layer> {
    let index = (count >= 16 && comp.layers.len() >= 16).then(|| {
        let mut index = std::collections::HashMap::with_capacity(comp.layers.len());
        for layer in comp.layers.iter() {
            index.entry(layer.id).or_insert(layer);
        }
        index
    });
    move |id| match &index {
        Some(index) => index.get(&id).copied(),
        None => comp.layer(id),
    }
}

/// Whether a layer can be picked by the user (Select All, Ctrl+Up/Down, a Timeline click): not
/// locked, and not hidden by the composition's Hide Shy Layers.
pub(crate) fn selectable(comp: &Comp, l: &Layer) -> bool {
    !(l.switches.locked || (comp.hide_shy && l.switches.shy))
}

/// The layers of `ids` a command may edit: locked layers are left alone, as in After Effects.
/// An error when every one of them is locked.
pub(crate) fn unlocked(s: &Session, cid: ItemId, ids: Vec<LayerId>, cmd: &str) -> Result<Vec<LayerId>> {
    let comp = s.project.comp(cid).ok_or(EngineError::NoComp)?;
    let lookup = layer_lookup(comp, ids.len());
    let locked = |id: &LayerId| lookup(*id).is_some_and(|l| l.switches.locked);
    match ids.iter().find(|id| locked(id)) {
        Some(first) if ids.iter().all(locked) => {
            let name = lookup(*first).map(|l| l.name.clone()).unwrap_or_default();
            Err(bad(cmd, format!("“{name}” is locked (Layer ▸ Switches ▸ Unlock All Layers)")))
        }
        _ => Ok(ids.into_iter().filter(|id| !locked(id)).collect()),
    }
}

/// `visible: [{layer, prop}]`: the properties the Timeline shows (J / K and Select All
/// Keyframes use only those, as in After Effects). `None` when not given (or `null`). The layer and
/// the prop uid take `2` and `2.0` alike; an entry that cannot be read is refused, not left out.
pub(crate) fn visible_p(p: &Value) -> Result<Option<Vec<(LayerId, effectcraft_project::Uid)>>> {
    let a = match p.get("visible") {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::Array(a)) => a,
        Some(v) => return Err(bad("", format!("`visible` is a list of {{layer, prop}}, not {v}"))),
    };
    let mut out = Vec::with_capacity(a.len());
    for v in a {
        let layer = uint_of(v.get("layer"), "layer")?.ok_or_else(|| bad("", format!("`visible` entry {v}: missing `layer`")))?;
        let prop = uint_of(v.get("prop"), "prop")?.ok_or_else(|| bad("", format!("`visible` entry {v}: missing `prop`")))?;
        out.push((LayerId(layer), prop));
    }
    Ok(Some(out))
}

/// `time` (seconds) or `frame` param, else the CTI.
pub(crate) fn time_p(s: &Session, p: &Value, comp: Option<&Comp>) -> Result<Tick> {
    let frame = int_p(p, "frame")?;
    if let Some(t) = f_p(p, "time") {
        return Ok(Tick::from_seconds_f64(t));
    }
    if let (Some(f), Some(c)) = (frame, comp) {
        return Ok(c.frame_rate.tick_of(f));
    }
    Ok(s.time())
}

pub(crate) fn layer_mut(p: &mut effectcraft_project::Project, cid: ItemId, lid: LayerId) -> Result<&mut Layer> {
    p.comp_mut(cid).ok_or(EngineError::NoComp)?.layer_mut(lid).ok_or(EngineError::Project(effectcraft_project::ProjectError::NoLayer(lid)))
}
