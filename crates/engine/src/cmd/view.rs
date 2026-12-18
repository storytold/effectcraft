//! View menu commands that change the project (guides, each comp's Resolution) or
//! headless-relevant editor state (the region of interest).

use effectcraft_project::{Guide, Resolution};
use effectcraft_render::three_d::Views3D;
use serde_json::{Value, json};

use super::{CommandSpec, always, bad, comp_id, f_p, has_comp, str_p};
use crate::{EngineError, Result, Session, cmd};

fn has_guides(s: &Session) -> std::result::Result<(), String> {
    has_comp(s)?;
    if s.active_comp().is_some_and(|c| !c.guides.is_empty()) { Ok(()) } else { Err("the composition has no guides".into()) }
}

fn add_guide(s: &mut Session, p: &Value) -> Result<Value> {
    let cid = comp_id(s, p)?;
    let vertical = match str_p(p, "orientation").unwrap_or("vertical") {
        "vertical" | "v" => true,
        "horizontal" | "h" => false,
        o => return Err(bad("view.addGuide", format!("orientation must be vertical or horizontal, not `{o}`"))),
    };
    let comp = s.project.comp(cid).ok_or(EngineError::NoComp)?;
    let percent = p.get("percent").and_then(Value::as_bool).unwrap_or(false);
    let default = if percent {
        50.0
    } else if vertical {
        comp.width as f64 / 2.0
    } else {
        comp.height as f64 / 2.0
    };
    let position = f_p(p, "position").filter(|v| v.is_finite()).unwrap_or(default);
    let n = s.edit(if percent { "Add Percentage Guide" } else { "Add Guide" }, None, |proj, _| {
        let c = proj.comp_mut(cid).ok_or(EngineError::NoComp)?;
        c.guides.push(Guide { vertical, position, percent });
        Ok(c.guides.len())
    })?;
    Ok(json!({"guides": n}))
}

/// View ▸ Convert Guides to Percentage / Pixels: every guide (or just `index`) changes unit
/// without moving on the comp.
fn convert_guides(s: &mut Session, p: &Value) -> Result<Value> {
    let cid = comp_id(s, p)?;
    let percent = match str_p(p, "to").unwrap_or("percent") {
        "percent" | "percentage" => true,
        "pixels" | "px" => false,
        o => return Err(bad("view.convertGuides", format!("`to` must be percent or pixels, not `{o}`"))),
    };
    let only = p.get("index").and_then(Value::as_u64).map(|i| i as usize);
    let n = s.project.comp(cid).ok_or(EngineError::NoComp)?.guides.len();
    if only.is_some_and(|i| i >= n) {
        return Err(bad("view.convertGuides", format!("no guide {} (the comp has {n})", only.unwrap_or(0))));
    }
    s.edit(if percent { "Convert Guides to Percentage" } else { "Convert Guides to Pixels" }, None, |proj, _| {
        let c = proj.comp_mut(cid).ok_or(EngineError::NoComp)?;
        let (w, h) = (c.width, c.height);
        for (i, g) in c.guides.iter_mut().enumerate() {
            if only.is_none_or(|o| o == i) {
                g.set_percent(percent, w, h);
            }
        }
        Ok(())
    })?;
    Ok(json!({"guides": n, "percent": percent}))
}

fn add_percent_guide(s: &mut Session, p: &Value) -> Result<Value> {
    let mut q = p.clone();
    if let Some(o) = q.as_object_mut() {
        o.insert("percent".into(), json!(true));
    }
    add_guide(s, &q)
}

fn clear_guides(s: &mut Session, p: &Value) -> Result<Value> {
    let cid = comp_id(s, p)?;
    s.edit("Clear Guides", None, |proj, _| {
        proj.comp_mut(cid).ok_or(EngineError::NoComp)?.guides.clear();
        Ok(())
    })?;
    Ok(Value::Null)
}

/// A count (`columns`, `rows`): a whole number from 0 to 100, rounded.
fn guide_count(p: &Value, key: &str) -> Result<Option<u32>> {
    let Some(v) = p.get(key).filter(|v| !v.is_null()) else { return Ok(None) };
    let n = v.as_f64().ok_or_else(|| bad("view.guideGrid", format!("`{key}` must be a number")))?;
    if !n.is_finite() || !(0.0..=100.0).contains(&n) {
        return Err(bad("view.guideGrid", format!("`{key}` must be a count from 0 to 100")));
    }
    Ok(Some(n.round() as u32))
}

/// A length in comp pixels (`columnGutter`, `marginTop`…): finite and not negative.
fn guide_px(p: &Value, key: &str) -> Result<Option<f64>> {
    let Some(v) = p.get(key).filter(|v| !v.is_null()) else { return Ok(None) };
    let n = v.as_f64().ok_or_else(|| bad("view.guideGrid", format!("`{key}` must be a number of pixels")))?;
    if !n.is_finite() || n < 0.0 {
        return Err(bad("view.guideGrid", format!("`{key}` must be a non-negative number of pixels")));
    }
    Ok(Some(n))
}

/// View ▸ Guide Grid...: a single-line grid of guides from counts, gutters and margins, instead of
/// one guide's pixel position at a time. Each margin edge gets a guide, and each gutter gets one
/// through its center (After Effects' guides are single lines; there are no paired column edges).
/// A zero gutter puts the divisions on the cell boundaries; lines closer than 0.01 px merge.
fn guide_grid(s: &mut Session, p: &Value) -> Result<Value> {
    let cid = comp_id(s, p)?;
    let comp = s.project.comp(cid).ok_or(EngineError::NoComp)?;
    let (w, h) = (f64::from(comp.width), f64::from(comp.height));
    let columns = guide_count(p, "columns")?.unwrap_or(0);
    let rows = guide_count(p, "rows")?.unwrap_or(0);
    let gutter = guide_px(p, "gutter")?;
    let column_gutter = guide_px(p, "columnGutter")?.or(gutter).unwrap_or(0.0);
    let row_gutter = guide_px(p, "rowGutter")?.or(gutter).unwrap_or(0.0);
    let margin = guide_px(p, "margin")?;
    let margin_top = guide_px(p, "marginTop")?.or(margin).unwrap_or(0.0);
    let margin_left = guide_px(p, "marginLeft")?.or(margin).unwrap_or(0.0);
    let margin_bottom = guide_px(p, "marginBottom")?.or(margin).unwrap_or(0.0);
    let margin_right = guide_px(p, "marginRight")?.or(margin).unwrap_or(0.0);
    let percent = p.get("percent").and_then(Value::as_bool).unwrap_or(false);
    let clear = p.get("clear").and_then(Value::as_bool).unwrap_or(false);
    if columns == 0 && rows == 0 && margin_top == 0.0 && margin_left == 0.0 && margin_bottom == 0.0 && margin_right == 0.0 {
        return Err(bad("view.guideGrid", "give columns, rows or a margin"));
    }
    let area_w = w - margin_left - margin_right;
    let area_h = h - margin_top - margin_bottom;
    // Only a requested axis needs room; margins alone can meet or cross and still put their
    // edge guides in the comp.
    if (columns > 0 && area_w <= 0.0) || (rows > 0 && area_h <= 0.0) {
        return Err(bad("view.guideGrid", "the margins leave no room inside the composition"));
    }
    let mut lines: Vec<(bool, f64)> = Vec::new();
    if margin_left > 0.0 {
        lines.push((true, margin_left));
    }
    if margin_right > 0.0 {
        lines.push((true, w - margin_right));
    }
    if margin_top > 0.0 {
        lines.push((false, margin_top));
    }
    if margin_bottom > 0.0 {
        lines.push((false, h - margin_bottom));
    }
    let mut edges = |vertical: bool, start: f64, length: f64, count: u32, gap: f64| -> Result<()> {
        if count == 0 {
            return Ok(());
        }
        let gaps = gap * f64::from(count.saturating_sub(1));
        if count > 1 && gaps >= length {
            let axis = if vertical { "column" } else { "row" };
            return Err(bad("view.guideGrid", format!("the {axis} gutters need {gaps} px, more than the {length} px between the margins")));
        }
        let size = (length - gaps) / f64::from(count);
        lines.push((vertical, start));
        lines.push((vertical, start + length));
        for i in 0..count.saturating_sub(1) {
            let end = start + f64::from(i) * (size + gap) + size;
            lines.push((vertical, end + gap / 2.0));
        }
        Ok(())
    };
    edges(true, margin_left, area_w, columns, column_gutter)?;
    edges(false, margin_top, area_h, rows, row_gutter)?;
    lines.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)));
    lines.dedup_by(|a, b| a.0 == b.0 && (a.1 - b.1).abs() < 0.01);
    let guides: Vec<Guide> = lines
        .into_iter()
        .map(|(vertical, position)| {
            let mut g = Guide { vertical, position, percent: false };
            if percent {
                g.set_percent(true, comp.width, comp.height);
            }
            g
        })
        .collect();
    if guides.iter().any(|g| !g.position.is_finite()) {
        return Err(bad("view.guideGrid", "the margins are too large for the guide positions"));
    }
    let added = guides.len();
    let vertical = guides.iter().filter(|g| g.vertical).count();
    let total = s.edit("Guide Grid", None, |proj, _| {
        let c = proj.comp_mut(cid).ok_or(EngineError::NoComp)?;
        if clear {
            c.guides.clear();
        }
        c.guides.extend(guides);
        Ok(c.guides.len())
    })?;
    Ok(json!({"guides": total, "added": added, "vertical": vertical, "horizontal": added - vertical, "cleared": clear}))
}

fn export_guides(s: &mut Session, p: &Value) -> Result<Value> {
    let path = str_p(p, "path").ok_or_else(|| bad("view.exportGuides", "missing `path`"))?;
    s.refuse_export(path)?;
    let comp = s.project.comp(comp_id(s, p)?).ok_or(EngineError::NoComp)?;
    let doc = json!({"effectcraftGuides": 1, "width": comp.width, "height": comp.height, "guides": comp.guides});
    let text = serde_json::to_string_pretty(&doc).unwrap_or_default();
    s.write_output(path, text.as_bytes())?;
    Ok(json!({"path": path, "guides": comp.guides.len()}))
}

fn import_guides(s: &mut Session, p: &Value) -> Result<Value> {
    let path = str_p(p, "path").ok_or_else(|| bad("view.importGuides", "missing `path`"))?;
    let cid = comp_id(s, p)?;
    let bytes = s.services.read_file(path).map_err(|e| EngineError::Other(format!("cannot read {path}: {e}")))?;
    let doc: Value = serde_json::from_slice(&bytes).map_err(|e| bad("view.importGuides", format!("not a guides file: {e}")))?;
    let guides: Vec<Guide> = serde_json::from_value(doc.get("guides").cloned().unwrap_or(json!([]))).map_err(|e| bad("view.importGuides", e.to_string()))?;
    let n = guides.len();
    s.edit("Import Guides", None, |proj, _| {
        proj.comp_mut(cid).ok_or(EngineError::NoComp)?.guides.extend(guides);
        Ok(())
    })?;
    Ok(json!({"imported": n}))
}

fn region_of_interest(s: &mut Session, p: &Value) -> Result<Value> {
    s.state.region_of_interest = match p.get("rect") {
        Some(Value::Array(a)) if a.len() == 4 => {
            let r = [0, 1, 2, 3].map(|i| a[i].as_f64().unwrap_or(0.0));
            if r[2] <= 0.0 || r[3] <= 0.0 {
                return Err(bad("view.setRegionOfInterest", "width and height must be positive"));
            }
            Some(r)
        }
        _ => None,
    };
    Ok(json!(s.state.region_of_interest))
}

/// View ▸ Resolution (and the Composition panel's Resolution popup): the comp's Resolution, saved
/// with the project but no undo step ([`Session::set_resolution`]).
fn set_resolution(s: &mut Session, p: &Value, r: Resolution) -> Result<Value> {
    let cid = comp_id(s, p)?;
    s.set_resolution(cid, r)?;
    Ok(json!({"comp": cid.0, "resolution": r.label(), "factor": r.factor()}))
}

/// View ▸ Resolution ▸ Custom: `factor` renders every n-th pixel; without one the frontend asks
/// for it (the Custom Resolution dialog).
fn custom_resolution(s: &mut Session, p: &Value) -> Result<Value> {
    match f_p(p, "factor") {
        Some(n) => set_resolution(s, p, Resolution::from_factor(n.round().clamp(1.0, 40.0) as u64)),
        None if p.get("factor").is_some_and(|v| !v.is_null()) => Err(bad("view.res.custom", "factor: a number from 1 to 40")),
        None => super::frontend(s, "view.res.custom", p),
    }
}

fn view_layout(s: &mut Session, p: &Value) -> Result<Value> {
    let n = p.get("views").and_then(Value::as_u64).ok_or_else(|| bad("view.layout", "views: 1|2|4"))?;
    if !matches!(n, 1 | 2 | 4) {
        return Err(bad("view.layout", "views: 1|2|4"));
    }
    s.state.view_layout = n as u8;
    if n == 2 {
        // Two views show the left and right panes (positions 0 and 3): an active top-right or
        // bottom-left pane hands over to the right one.
        for vs in s.state.views3d.values_mut() {
            if !vs.shown(2).contains(&vs.active()) {
                vs.activate(Views3D::HOME);
            }
        }
    }
    Ok(json!({"views": n}))
}

fn share_view_options(s: &mut Session, p: &Value) -> Result<Value> {
    s.state.share_view_options = super::b_p(p, "value").unwrap_or(!s.state.share_view_options);
    Ok(json!(s.state.share_view_options))
}

/// Settings ▸ 3D ▸ Extended Viewer: 3D views (custom views, or Draft 3D) show the pasteboard
/// around the comp frame with the layers that reach onto it.
fn extended_viewer(s: &mut Session, p: &Value) -> Result<Value> {
    let v = super::b_p(p, "value").unwrap_or(!s.prefs.three_d.extended_viewer);
    if v != s.prefs.three_d.extended_viewer {
        s.prefs.three_d.extended_viewer = v;
        s.prefs_changed();
        s.save_prefs();
    }
    Ok(json!(v))
}

/// A `view.res.*` command setting one [`Resolution`].
macro_rules! res {
    ($id:literal, $label:literal, [$($m:literal),*], $sc:expr, $r:ident) => {
        cmd!($id, $label, [$($m),*], $sc, "{comp?}", has_comp, |s, p| set_resolution(s, p, Resolution::$r))
    };
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            "view.addGuide",
            "Add Guide...",
            ["View"],
            None,
            "{orientation?: vertical|horizontal, position? (comp px, or percent with percent: true), percent?: bool}",
            has_comp,
            add_guide
        ),
        cmd!(
            "view.addPercentGuide",
            "Add Percentage Guide...",
            ["View"],
            None,
            "{orientation?: vertical|horizontal, position? (percent of the comp)}",
            has_comp,
            add_percent_guide
        ),
        cmd!(
            "view.guideGrid",
            "Guide Grid...",
            ["View"],
            None,
            "{comp?, columns? (0..=100), rows? (0..=100), columnGutter? (px), rowGutter? (px), gutter? (px for both), marginLeft? (px), marginTop? (px), marginRight? (px), marginBottom? (px), margin? (px for all four), clear? (clear the existing guides first), percent? (percentage guides); guides sit at margin edges and gutter centers}",
            has_comp,
            guide_grid
        ),
        cmd!("view.convertGuides", "Convert Guides to Percentage", ["View"], None, "{comp?, to?: percent|pixels, index?}", has_guides, convert_guides),
        cmd!("view.clearGuides", "Clear Guides", ["View"], None, "{comp?}", has_guides, clear_guides),
        cmd!("view.importGuides", "Import Guides...", ["View"], None, "{path}", has_comp, import_guides),
        cmd!("view.exportGuides", "Export Guides...", ["View"], None, "{path}", has_guides, export_guides),
        res!("view.res.full", "Full", ["View", "Resolution"], Some("Cmd+J"), Full),
        res!("view.res.half", "Half", ["View", "Resolution"], Some("Cmd+Shift+J"), Half),
        res!("view.res.third", "Third", ["View", "Resolution"], None, Third),
        res!("view.res.quarter", "Quarter", ["View", "Resolution"], Some("Cmd+Alt+Shift+J"), Quarter),
        cmd!(
            "view.res.custom",
            "Custom...",
            ["View", "Resolution"],
            Some("Cmd+Alt+J"),
            "{factor?: 1..40 (render every n-th pixel), comp?}",
            has_comp,
            custom_resolution
        ),
        // The Composition panel's Resolution popup (not in the View menu).
        res!("view.res.auto", "Resolution: Auto", [], None, Auto),
        cmd!(
            "view.layout",
            "Switch View Layout",
            [],
            None,
            "{views: 1|2|4} (2 views show the left and right panes: the right one becomes active when the active pane is not shown)",
            has_comp,
            view_layout
        ),
        cmd!("view.shareViewOptions", "Share View Options", ["View", "Switch View Layout"], None, "{value?}", has_comp, share_view_options),
        cmd!("view.extendedViewer", "Extended Viewer", [], None, "{value?}", always, extended_viewer),
        cmd!("view.setRegionOfInterest", "Region of Interest", [], None, "{rect?: [x, y, w, h] | null}", always, region_of_interest),
    ]
}
