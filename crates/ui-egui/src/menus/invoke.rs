use super::frontend::{file_dialog, frontend, run_engine};
use super::*;

pub fn panel_command_id(p: PanelKind) -> String {
    format!("window.panel.{}", p.id())
}

/// The reveal shortcuts (P, S, R, T, A, E, M, F, L…). `add` (Shift+key) adds the property to
/// (or removes it from) those already revealed instead of replacing them.
pub fn reveal(app: &mut EffectcraftApp, kind: &str, now: f64, add: bool) {
    // The double-press shortcuts: the same key again within 0.6 s reveals its second set (LL
    // Waveform, TT Mask Opacity, MM all mask properties, EE Expressions, RR Time Remap, AA
    // Material Options, PP paint / Roto Brush / Puppet, SS selected properties, FF missing
    // effects). A single M shows Mask Path.
    let double = |k: &str| -> Option<&'static str> {
        Some(match k {
            "levels" => "waveform",
            "opacity" => "maskOpacity",
            "masks" => "masks",
            "effects" => "expressions",
            "rotation" => "timeRemap",
            "anchor" => "material",
            "position" => "paint",
            "scale" => "selected",
            "feather" => "missingEffects",
            _ => return None,
        })
    };
    let pressed = kind;
    // (With Shift a second press removes the property again instead.)
    let again = !add && matches!(app.last_reveal.take(), Some((k, t)) if k == pressed && now - t < 0.6);
    app.last_reveal = Some((if again { String::new() } else { pressed.to_string() }, now));
    let kind = match (again, double(pressed)) {
        (true, Some(d)) => {
            // The second press replaces what the first one revealed.
            let first = if pressed == "masks" { "maskPath" } else { pressed };
            app.ui.timeline.reveal.retain(|k| k != first);
            d
        }
        _ if pressed == "masks" => "maskPath",
        _ => pressed,
    };
    let targets = reveal_targets(app);
    let tl = &mut app.ui.timeline;
    let present = tl.reveal.iter().any(|k| k == kind);
    let mut kinds = tl.reveal.clone();
    if add {
        if present {
            kinds.retain(|k| k != kind);
        } else {
            kinds.retain(|k| !matches!(k.as_str(), "props" | "shapeContents") || !tl.reveal_props.is_empty());
            kinds.push(kind.to_string());
        }
    } else if present && kinds.len() == 1 {
        kinds.clear();
    } else {
        kinds = vec![kind.to_string()];
    }
    tl.apply_reveal(&targets, kinds.clone());
    crate::panels::timeline::open_revealed(app, &targets, &kinds);
}

/// Show Time Remap on the layers of a `layer.enableTimeRemap` (`layers` by id, else the
/// selected ones) that have it now.
fn reveal_time_remap(app: &mut EffectcraftApp, params: &Value) {
    let asked: Vec<u64> = match params.get("layers").and_then(Value::as_array) {
        Some(a) => a.iter().filter_map(Value::as_u64).collect(),
        None => app.session.state.selected_layers.iter().map(|l| l.0).collect(),
    };
    let Some(comp) = app.session.active_comp() else { return };
    let layers: Vec<u64> = comp.layers.iter().filter(|l| asked.contains(&l.id.0) && l.props.get("timeRemap").is_some()).map(|l| l.id.0).collect();
    if !layers.is_empty() {
        app.ui.timeline.apply_reveal(&layers, vec!["timeRemap".into()]);
    }
}

/// After Alt+Shift+P (A, S, R, T) the Timeline shows the property on each layer it keyed, as in
/// After Effects: added to what a reveal shortcut shows, else with the layer's Transform twirled
/// open, else alone like P.
fn reveal_keyed(app: &mut EffectcraftApp, keyed: &Value, kind: &str) {
    let layers: std::collections::BTreeSet<u64> = keyed.as_array().into_iter().flatten().filter_map(|k| k.get("layer").and_then(Value::as_u64)).collect();
    let Some(comp) = app.session.active_comp() else { return };
    let tl = &mut app.ui.timeline;
    for id in layers {
        let shown = tl.layer_reveal.get(&id).filter(|k| !k.is_empty()).cloned();
        match shown {
            Some(mut kinds) => {
                if !kinds.iter().any(|k| k == kind) {
                    kinds.push(kind.to_string());
                    tl.layer_reveal.insert(id, kinds);
                }
            }
            None if tl.open_layers.contains(&id) => {
                if let Some(tr) = comp.layer(effectcraft_engine::project::LayerId(id)).and_then(|l| l.transform()) {
                    tl.open_groups.insert(tr.uid);
                }
            }
            None => {
                tl.open_layers.insert(id);
                tl.layer_reveal.insert(id, vec![kind.to_string()]);
            }
        }
    }
}

/// The layers a reveal shortcut acts on: the selected ones, else every layer of the active comp.
fn reveal_targets(app: &EffectcraftApp) -> Vec<u64> {
    if app.session.state.selected_layers.is_empty() {
        app.session.active_comp().map(|c| c.layers.iter().map(|l| l.id.0).collect()).unwrap_or_default()
    } else {
        app.session.state.selected_layers.iter().map(|l| l.0).collect()
    }
}

/// The arrow keys nudge the selected layers 1 pixel at the viewer's magnification (`up`,
/// `down`, `left`, `right`), 10 with Shift (`up10`…), as After Effects does, so zoomed in
/// they move by fractions of a comp pixel. From any panel except Project, Effects & Presets, Render Queue and the Flowchart (which own the
/// arrow keys for its own keyboard navigation, #961); not while typing, with a dialog or
/// menu open. With mask points selected the arrows move the points instead (#1288).
fn nudge(app: &mut EffectcraftApp, ctx: &egui::Context, dir: &str) -> Result<Value, String> {
    let (side, n) = match dir.strip_suffix("10") {
        Some(side) => (side, 10.0),
        None => (dir, 1.0),
    };
    let (x, y) = match side {
        "up" => (0.0, -n),
        "down" => (0.0, n),
        "left" => (-n, 0.0),
        "right" => (n, 0.0),
        _ => return Err(format!("unknown nudge `{dir}`")),
    };
    let st = &app.session.state;
    if matches!(app.ui.focused, PanelKind::Project | PanelKind::EffectsPresets | PanelKind::RenderQueue | PanelKind::Flowchart)
        || (st.selected_layers.is_empty() && st.selected_vertices.is_empty())
        || st.text_edit.is_some()
    {
        return Ok(Value::Null);
    }
    // Screen pixels per comp pixel.
    let zoom = (app.ui.viewer.zoom.unwrap_or_else(|| crate::panels::viewer::last_fit(ctx)) * ctx.pixels_per_point()) as f64;
    let k = if zoom.is_finite() && zoom > 1e-6 { 1.0 / zoom } else { 1.0 };
    if let Some(&v) = st.selected_vertices.first() {
        return match vertex_delta(app, v, [x * k, y * k]) {
            Some(d) => run_engine(app, ctx, "mask.moveVertices", json!({"delta": d})),
            None => Ok(Value::Null),
        };
    }
    run_engine(app, ctx, "layer.nudge", json!({"x": x * k, "y": y * k}))
}

/// A numeric-keypad digit: adds to the layer number being typed (digits within
/// [`crate::state::LAYER_NUMBER_WINDOW`] of each other make one number, so 1 then 2 is 12) and
/// selects that layer at once. A number with no layer keeps the selection and says so.
fn type_layer_number(app: &mut EffectcraftApp, ctx: &egui::Context, digit: &str, now: f64) -> Result<Value, String> {
    if digit.len() != 1 || !digit.as_bytes()[0].is_ascii_digit() {
        return Err(format!("unknown layer number digit `{digit}`"));
    }
    // The keyboard dispatcher doesn't send these commands from another panel, but automation and
    // the control channel can: they get an error instead of a success that selected nothing.
    if !layer_numbers_focused(app) {
        app.ui.layer_number = None;
        return Err(crate::i18n::tr("Layer numbers are typed in the Timeline or Composition panel").to_string());
    }
    let digits = match app.ui.layer_number.take() {
        Some((d, at)) if now - at <= crate::state::LAYER_NUMBER_WINDOW && d.len() < LAYER_NUMBER_DIGITS => d + digit,
        _ => digit.to_string(),
    };
    app.ui.layer_number = Some((digits.clone(), now));
    let n: usize = digits.parse().map_err(|_| format!("bad layer number `{digits}`"))?;
    let count = app.session.active_comp().ok_or_else(|| crate::i18n::tr("No composition is open").to_string())?.layers.len();
    if n == 0 || n > count {
        return Err(crate::i18n::tr_args("No layer {} in this composition", &[&n]));
    }
    run_engine(app, ctx, "layer.select", json!({"layers": [format!("#{n}")]}))
}

/// Whether a numeric-keypad 0 continues a layer number being typed (1 then 0 is 10) rather than
/// running its own shortcut (Preview).
pub(super) fn continues_layer_number(app: &EffectcraftApp) -> bool {
    layer_numbers_focused(app)
        && app.ui.layer_number.as_ref().is_some_and(|(d, at)| d.len() < LAYER_NUMBER_DIGITS && app.now() - at <= crate::state::LAYER_NUMBER_WINDOW)
}

/// The most digits a typed layer number has.
const LAYER_NUMBER_DIGITS: usize = 3;

/// Layer numbers are typed in the Timeline or a Composition viewer.
pub(super) fn layer_numbers_focused(app: &EffectcraftApp) -> bool {
    matches!(app.ui.focused, PanelKind::Timeline | PanelKind::Composition | PanelKind::Viewer(_))
}

/// Like a drag, every selected point takes the first one's local-space delta.
fn vertex_delta(app: &EffectcraftApp, v: effectcraft_engine::VertexRef, d: [f64; 2]) -> Option<[f64; 2]> {
    use effectcraft_engine::geom::vec2;
    use effectcraft_engine::render::{EvalCtx, three_d};

    let s = &app.session;
    let (cid, comp) = (s.active_comp_id()?, s.active_comp()?);
    let layer = comp.layer(v.layer)?;
    let ectx = EvalCtx { expr: s.expr.as_deref(), ..EvalCtx::new(&s.project, cid, comp, s.time()) };
    let mut l2c = match s.view_camera(cid) {
        Some(cam) if layer.is_3d() => three_d::layer_to_view(&ectx, layer, &cam),
        _ => ectx.layer_to_comp(layer).0,
    };
    if l2c.is_affine() {
        return crate::panels::viewer::path_vertex_delta(&l2c.inverse()?, [0.0; 2], d);
    }
    let path_group = layer.props.find_group(v.mask)?;
    let value = ectx.value(layer, path_group.get("path")?);
    let point = value.as_path()?.vertices.get(v.index)?;
    if let Some(item) = effectcraft_engine::render::shapes::item_matrix(&ectx, layer, v.mask) {
        l2c = l2c * item;
    }
    let position = l2c.apply(vec2(point[0], point[1]));
    crate::panels::viewer::path_vertex_delta(&l2c.inverse()?, [position.x, position.y], d)
}

pub(super) fn no_params(p: &Value) -> bool {
    p.as_object().is_none_or(|m| m.is_empty())
}

/// Add to Render Queue without parameters while the Project panel has focus queues the comps
/// selected there, all of them, rather than the active comp (#3726).
fn selected_comps(app: &EffectcraftApp, params: Value) -> Value {
    if !no_params(&params) || app.ui.focused != PanelKind::Project {
        return params;
    }
    let s = &app.session;
    let comps: Vec<u64> = s.state.project_selection.iter().filter(|i| s.project.comp(**i).is_some()).map(|i| i.0).collect();
    match comps[..] {
        [] => params,
        [comp] => json!({"comp": comp}),
        _ => json!({"comps": comps}),
    }
}

/// `{"comp": id}` and nothing else: Composition Settings opens on that comp instead of
/// applying no settings to it.
fn only_comp(p: &Value) -> Option<effectcraft_engine::project::ItemId> {
    let m = p.as_object().filter(|m| m.len() == 1)?;
    m.get("comp")?.as_u64().map(effectcraft_engine::project::ItemId)
}

/// `agents.settings`: the agent settings and the link's state, or with params, saves them. Only the
/// person may change them: an agent's request or input (`Session::command_gate`) is refused.
#[cfg(not(target_arch = "wasm32"))]
fn agent_settings(app: &mut EffectcraftApp, params: &Value) -> Result<Value, String> {
    let changes = params.as_object().is_some_and(|p| !p.is_empty());
    if changes && app.session.command_gate.is_some() {
        return Err("Agents can't change the agent settings: only the person can, in Settings › AI Agents.".into());
    }
    match app.agents.as_mut() {
        Some(agents) => agents.command(params),
        None => Err("This window doesn't take agents (a Nightly session, or one without a settings folder).".into()),
    }
}

/// Whether [`invoke`]'s result says the command waits on a dialog (a guard or a form deferred it
/// until the user answers, `{"dialog": …}`).
pub fn waits_on_dialog(result: &Value) -> bool {
    result.get("dialog").is_some()
}

/// A move command's `before`: the column to go before, or `None` (missing or null) for the end.
fn before_param<'a>(params: &'a Value, command: &str) -> Result<Option<&'a str>, String> {
    match params.get("before") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(b)) => Ok(Some(b.as_str())),
        Some(_) => Err(format!("{command}: `before` must be a column name or null")),
    }
}

/// `render.addOutputModule` from the window.
fn add_output_module(app: &mut EffectcraftApp, ctx: &egui::Context, params: Value) -> Result<Value, String> {
    let mut params = if params.is_object() { params } else { json!({}) };
    let selected = crate::panels::render_queue::Selection::read(ctx).anchor.filter(|id| app.session.project.render_queue.iter().any(|i| i.id == *id));
    if let Some(id) = selected {
        params["item"] = json!(id);
    }
    let added = run_engine(app, ctx, "render.addOutputModule", params)?;
    if let Some(id) = added.get("id").and_then(Value::as_u64) {
        app.show_panel(PanelKind::RenderQueue);
        crate::panels::render_queue::open_item(ctx, id);
    }
    Ok(added)
}

/// Execute a UI or engine command by id.
pub fn invoke(app: &mut EffectcraftApp, ctx: &egui::Context, id: &str, params: Value) -> Result<Value, String> {
    crate::control::check_script_render(app, id)?;
    if matches!(id, "edit.undo" | "edit.redo")
        && no_params(&params)
        && app.session.command_gate.is_none()
        && app.pending_svg_paste.as_ref().is_some_and(|paste| paste.matches_context(app, ctx))
    {
        if id == "edit.undo" {
            app.pending_svg_paste = None;
            app.ui.status = crate::i18n::tr("Clipboard paste canceled").into();
            return Ok(Value::Null);
        }
        return Err(crate::i18n::tr(super::clipboard::PASTE_PENDING).into());
    }
    #[cfg(not(target_arch = "wasm32"))]
    if id == crate::agents::SETTINGS_COMMAND {
        return agent_settings(app, &params);
    }
    // An agent's request or input (`Session::command_gate`): a UI id never reaches the engine's
    // check, so it is checked here; engine ids are checked when they run.
    if effectcraft_engine::find_command(id).is_none() {
        app.session.check_gate(id, &params)?;
    }
    if matches!(id, "effects.copyPresetsFolderPath" | "mediaBrowser.copySourcePath") {
        return frontend(app, ctx, id, params);
    }
    // Layer ▸ New ▸ Text (menu, shortcut, context menus) puts an insertion point in the centre of
    // the comp, as After Effects does, so typing goes into Source Text rather than running
    // shortcuts (#866). `engine.execute` keeps the headless default.
    if id == "layer.newText" && no_params(&params) {
        return run_engine(app, ctx, id, json!({"text": "", "edit": true}));
    }
    // A new folder (File ▸ New, its shortcut, the Project panel's button and context menu) opens
    // with its name ready to type, as in After Effects (#1658). The command selects it.
    // `engine.execute` keeps the headless default. Items dropped on the New Folder button (only
    // `items`, #3196) open the name too.
    if id == "project.newFolder" && (no_params(&params) || params.as_object().is_some_and(|m| m.len() == 1 && m.contains_key("items"))) {
        let dropped = params.get("items").is_some();
        let r = run_engine(app, ctx, id, params);
        if let Ok(v) = &r {
            // Open a folder that items were dropped into, so they stay in view.
            if dropped && let Some(f) = v.get("item").and_then(Value::as_u64) {
                app.ui.project_open_folders.insert(f);
            }
            app.show_panel(PanelKind::Project);
            crate::panels::project::begin_rename(app, ctx);
        }
        return r;
    }
    // The Project-panel focus redirects apply only while no text edit is open: creating a text
    // layer leaves focus on Project while the insertion point lives in the comp, so during an
    // edit these commands address the text context — redirected, Deselect All would clear a
    // project selection the user is not looking at and silently swallow the edit's own end.
    if no_params(&params) && app.ui.focused == PanelKind::Project && app.session.state.text_edit.is_none() {
        match id {
            "edit.duplicate" => return run_engine(app, ctx, "project.duplicate", json!({})),
            "edit.selectAll" => {
                let items: Vec<u64> = crate::panels::project::visible_rows(app)
                    .into_iter()
                    .filter(|(id, _)| app.ui.project_search.is_empty() || app.session.project.item(*id).is_some_and(|it| !it.is_folder()))
                    .map(|(id, _)| id.0)
                    .collect();
                return run_engine(app, ctx, "project.select", json!({"items":items}));
            }
            "edit.deselectAll" => return run_engine(app, ctx, "project.select", json!({"items":[]})),
            "edit.cut" | "edit.copy" | "edit.paste" | "edit.copyWithPropertyLinks" | "edit.copyWithRelativePropertyLinks" | "edit.copyExpressionOnly" => {
                return Err("Project clipboard actions are not supported yet".into());
            }
            _ => {}
        }
    }
    // Composition ▸ Add Output Module goes to the Render Queue's selected item (the engine's own
    // default is the last one) and opens it, so what will be written is in view. An agent's
    // request keeps the engine's default.
    if id == "render.addOutputModule" && app.session.command_gate.is_none() && params.get("item").is_none() && params.get("index").is_none() {
        return add_output_module(app, ctx, params);
    }
    // Close follows panel focus too: with the Render Queue active, Cmd+W closes that panel and
    // leaves the active composition open (it used to close the composition next to it).
    if id == "file.close" && no_params(&params) && app.ui.focused == PanelKind::RenderQueue {
        app.apply_dock(craft_behavior::dock::Action::close(PanelKind::RenderQueue))?;
        // The focus goes to a panel that is still there, so the next Close acts on the composition
        // instead of on the queue that is gone.
        let next = [PanelKind::Timeline, PanelKind::Composition, PanelKind::Project].into_iter().find(|p| panel_shown(app, *p)).unwrap_or(PanelKind::Project);
        app.show_panel(next);
        app.focus_panel(ctx, next);
        // Activating a passive viewer emits OpenComp, which raises Timeline. Finish that routing
        // before restoring the destination panel, including when they share the same tab group.
        app.handle_events(ctx);
        app.show_panel(next);
        return Ok(Value::Null);
    }
    // System clipboard artwork is pasted as a shape layer.
    if id == "edit.paste" && no_params(&params) && app.session.state.text_edit.is_none() {
        return super::clipboard::paste(app, ctx);
    }
    // Clear follows panel focus, including the Edit menu and keyboard shortcut. An open text
    // edit stands down: the user is working in a composition, and the Project-panel redirect
    // would delete it without asking when nothing uses it (#2227).
    if id == "edit.clear" && params.as_object().is_some_and(|p| p.is_empty()) && app.ui.focused == PanelKind::Project {
        if app.session.state.text_edit.is_some() {
            return Ok(Value::Null);
        }
        // Through `invoke`, so deleting items that compositions use still asks first (M3.16).
        return invoke(app, ctx, "project.delete", json!({}));
    }
    if id == "edit.clear" && params.as_object().is_some_and(|p| p.is_empty()) && app.ui.focused == PanelKind::RenderQueue {
        let order: Vec<u64> = app.session.project.render_queue.iter().map(|i| i.id).collect();
        let selected = crate::panels::render_queue::Selection::read(ctx).in_order(&order);
        return match selected.first() {
            Some(_) => run_engine(app, ctx, "renderQueue.remove", json!({"items": selected})),
            None => Err("select a Render Queue item first".into()),
        };
    }
    // Duplicate follows panel focus too: in the Render Queue it copies the selected item (#3668),
    // as its context menu's Duplicate does, instead of reporting that no layer is selected. The
    // copy takes the selection, so Duplicate again copies the copy.
    if id == "edit.duplicate" && no_params(&params) && app.ui.focused == PanelKind::RenderQueue {
        if app.session.is_rendering() {
            return Err("the Render Queue is rendering".into());
        }
        let key = egui::Id::unique("rq-ui");
        let selected = ctx.data(|d| d.get_temp::<(Vec<u64>, Option<u64>)>(key)).and_then(|(_, id)| id);
        let Some(item) = selected else { return Err("select a Render Queue item first".into()) };
        let out = run_engine(app, ctx, "renderQueue.duplicate", json!({"item": item}))?;
        if let Some(copy) = out.get("item").and_then(Value::as_u64) {
            let mut state: (Vec<u64>, Option<u64>) = ctx.data(|d| d.get_temp(key)).unwrap_or_default();
            state.1 = Some(copy);
            ctx.data_mut(|d| d.insert_temp(key, state));
        }
        return Ok(out);
    }
    // Shift+Delete deletes the Project panel's selection without asking; it does nothing in the
    // other panels.
    if id == "project.deleteWithoutConfirmation" {
        if app.ui.focused != PanelKind::Project {
            return Ok(Value::Null);
        }
        return crate::panels::delete_items::delete_confirmed(app, ctx, json!({}));
    }
    let now = app.now();
    // Closing a modified project asks to save it first; the command runs once answered.
    if crate::panels::unsaved::guard(app, id, &params) {
        return Ok(json!({"dialog": "unsavedChanges"}));
    }
    // Deleting Project items that compositions use asks first, as in After Effects.
    if crate::panels::delete_items::guard(app, id, &params) {
        return Ok(json!({"dialog": "deleteItems"}));
    }
    if crate::panels::purge_confirm::guard(app, id, &params) {
        return Ok(json!({"dialog": "purgeCaches"}));
    }
    // Un-precompose that would change the picture lists why and asks before unpacking anyway.
    if crate::panels::unprecompose::guard(app, id, &params)? {
        return Ok(json!({"dialog": "unprecompose"}));
    }
    // An After Effects import with a path that loses something asks first (the menu's file
    // dialog asks in `run_with_picked`).
    if params.get("path").is_some() && crate::panels::aep_losses::guard(app, id, &params)? {
        return Ok(json!({"dialog": "aepLosses"}));
    }
    // J / K and Select All Keyframes act on what the Timeline shows (its revealed properties).
    if matches!(id, "time.nextKey" | "time.previousKey" | "keys.selectAll")
        && ["visible", "layers", "layer", "prop"].iter().all(|k| params.get(*k).is_none())
        && let Some(c) = app.session.active_comp_arc()
    {
        let mut p = if params.is_object() { params.clone() } else { json!({}) };
        p["visible"] = json!(crate::panels::timeline::visible_props(app, &c));
        return run_engine(app, ctx, id, p);
    }
    // New Camera/Light and Camera/Light Settings without parameters open their dialogs.
    if crate::panels::dialogs_3d::route(app, id, &params)? {
        return Ok(Value::Null);
    }
    // New 3D Primitive without parameters opens its dialog.
    if crate::panels::primitive_dialog::route(app, id, &params)? {
        return Ok(Value::Null);
    }
    // Layer Settings on a solid, adjustment layer or null opens its settings dialog.
    if crate::panels::dialogs::route_layer_settings(app, id, &params)? {
        return Ok(Value::Null);
    }
    // Layer ▸ Layer Styles ▸ <style> from the menu adds the style and opens the dialog on it.
    if crate::panels::layer_styles_dialog::route(app, id, &params)? {
        return Ok(Value::Null);
    }
    // Shared docking: `window.dockAction`, craft-ui's `window.panel.*` commands, `ui.dock`,
    // `ui.dock.reset` and `window.panelWindow`.
    if let Some(result) = crate::dock_ui::route(app, ctx, id, &params) {
        return result;
    }
    // Legacy per-panel / per-workspace ids (`window.panel.Project`, `window.workspace.default`).
    if let Some(rest) = id.strip_prefix("window.panel.") {
        return frontend(app, ctx, "window.panel", json!({"panel": rest}));
    }
    if let Some(ws) = id.strip_prefix("window.workspace.") {
        if ws == "reset" {
            return frontend(app, ctx, "window.resetWorkspace", json!({}));
        }
        return frontend(app, ctx, "window.workspace", json!({"name": ws}));
    }
    if let Some(t) = id.strip_prefix("tool.") {
        // The camera tools: the Orbit, Pan and Dolly slots, each showing the variant last picked
        // from its flyout. C cycles the three; 1, 2 and 3 pick one.
        let camera_tool = |g: usize| {
            let lead = [Tool::Orbit, Tool::PanCamera, Tool::Dolly].get(g).copied().unwrap_or(Tool::Orbit);
            let Some(si) = Tool::SLOTS.iter().position(|s| s.contains(&lead)) else { return lead };
            let slot = Tool::SLOTS.get(si).copied().unwrap_or(&[]);
            app.ui.slot_tools.get(si).copied().filter(|x| slot.contains(x)).unwrap_or(lead)
        };
        let group = match t {
            "camera" => Some(app.ui.tool.camera_group().map_or(0, |g| (g + 1) % 3)),
            "orbit" => Some(0),
            "panCamera" => Some(1),
            "dolly" => Some(2),
            _ => None,
        };
        if let Some(g) = group {
            let next = camera_tool(g);
            app.ui.tool = next;
            return Ok(json!({"tool": next}));
        }
        // Slot shortcuts cycle through the slot's tools.
        let slot = match t {
            "shape" => Some(8),
            "pen" => Some(9),
            "type" => Some(10),
            "brush" => Some(11),
            "rotoBrush" => Some(14),
            "puppet" => Some(15),
            _ => None,
        };
        if let Some(si) = slot {
            let tools: Vec<Tool> = match si {
                11 => vec![Tool::Brush, Tool::Clone, Tool::Eraser],
                _ => crate::state::Tool::SLOTS[si].to_vec(),
            };
            let cur = tools.iter().position(|x| *x == app.ui.tool);
            let next = match cur {
                Some(i) => tools[(i + 1) % tools.len()],
                None => app.ui.slot_tools.get(si).copied().filter(|x| tools.contains(x)).unwrap_or(tools[0]),
            };
            app.ui.tool = next;
            if si < app.ui.slot_tools.len() && si != 11 {
                app.ui.slot_tools[si] = next;
            }
            return Ok(json!({"tool": next}));
        }
        let tool = Tool::from_name(t).ok_or_else(|| format!("unknown tool `{t}`"))?;
        app.ui.tool = tool;
        return Ok(json!({"tool": tool}));
    }
    if let Some(dir) = id.strip_prefix("viewer.nudge.") {
        return nudge(app, ctx, dir);
    }
    if let Some(k) = id.strip_prefix("timeline.reveal.") {
        if k == "animated" {
            return run_engine(app, ctx, "anim.reveal", json!({"kind": "keyframes"}));
        }
        // Reveal Source Text In Timeline (the Type tool's text menu) shows it on the layers it names
        // and never hides it again, and brings the Timeline up so the row is seen.
        if k == "sourceText" {
            let layers: Vec<u64> = match params.get("layers") {
                None => reveal_targets(app),
                Some(a) => a
                    .as_array()
                    .ok_or_else(|| "`layers` must be an array of layer ids".to_string())?
                    .iter()
                    .map(|v| v.as_u64().ok_or_else(|| format!("`layers` must hold integer layer ids, not {v}")))
                    .collect::<Result<_, _>>()?,
            };
            app.ui.timeline.apply_reveal(&layers, vec!["sourceText".into()]);
            app.show_panel(PanelKind::Timeline);
            // The Timeline takes over from an open text edit, as a click in it does.
            crate::panels::viewer_text::panel_clicked(app, ctx, PanelKind::Timeline);
            return Ok(Value::Null);
        }
        reveal(app, k, now, false);
        return Ok(Value::Null);
    }
    if let Some(k) = id.strip_prefix("timeline.keyAt.") {
        let r = run_engine(app, ctx, "keys.toggleTransform", json!({"prop": k}))?;
        reveal_keyed(app, &r, k);
        return Ok(r);
    }
    if let Some(k) = id.strip_prefix("timeline.revealAdd.") {
        reveal(app, k, now, true);
        return Ok(json!({"revealed": app.ui.timeline.reveal}));
    }
    // U reveals keyframed properties; UU (pressed twice quickly) all modified properties; U
    // again later hides them.
    if id == "anim.reveal" && params.get("kind").and_then(Value::as_str) == Some("keyframes") {
        let last = app.last_reveal.take();
        app.last_reveal = Some(("keyframes".into(), now));
        match last {
            Some((k, t)) if k == "keyframes" && now - t < 0.6 => {
                return run_engine(app, ctx, "anim.reveal", json!({"kind": "modified"}));
            }
            Some((k, _)) if k == "keyframes" && (app.ui.timeline.reveal == ["props"] || app.ui.timeline.reveal == ["props", "shapeContents"]) => {
                let targets = reveal_targets(app);
                app.ui.timeline.apply_reveal(&targets, vec![]);
                return Ok(json!({"revealed": 0}));
            }
            _ => {}
        }
    }
    // A UI-only command (not in the engine's menus), so `frontend` gets it from here.
    if id == "window.maximizeApp" {
        return frontend(app, ctx, id, params);
    }
    // Docking: {panel, anchor, zone: center|left|right|top|bottom}, {panel, rect?}, {panel?}.
    if let Some(op) = id.strip_prefix("window.").filter(|o| matches!(*o, "maximizePanel" | "dockPanel" | "floatPanel" | "closePanel")) {
        let panel_of = |k: &str| params.get(k).and_then(Value::as_str).map(|s| PanelKind::from_name(s).ok_or(format!("unknown panel `{s}`")));
        match op {
            "maximizePanel" => {
                let p = match panel_of("panel") {
                    Some(p) => p?,
                    None => app.panel_at(ctx.pointer_hover_pos()),
                };
                app.toggle_maximize(p);
                return Ok(json!({"maximized": app.ui.maximized}));
            }
            "closePanel" => {
                let p = panel_of("panel").ok_or("closePanel: need `panel`")??;
                if app.ui.dock.is_open(p) {
                    app.apply_dock(craft_behavior::dock::Action::close(p))?;
                }
                return Ok(Value::Null);
            }
            "floatPanel" => {
                let p = panel_of("panel").ok_or("floatPanel: need `panel`")??;
                let r = match params.get("rect") {
                    Some(value) => {
                        let rect = serde_json::from_value::<[f32; 4]>(value.clone()).map_err(|_| "rect must contain four finite numbers")?;
                        if !rect.iter().all(|v| v.is_finite()) {
                            return Err("rect must contain four finite numbers".into());
                        }
                        crate::dock_command::rect_of(rect)
                    }
                    None => crate::dock_ui::default_float_rect(ctx.content_rect()),
                };
                app.apply_dock(craft_behavior::dock::Action::float(p, r)).map_err(|e| format!("can't undock {}: {e}", p.title()))?;
                return Ok(Value::Null);
            }
            _ => {
                // craft-ui's `window.panel.dock`: zones center/tab, left/right/top/bottom (a split
                // beside the anchor), above/below; without an anchor a side zone docks along that
                // edge of the whole workspace.
                let p = panel_of("panel").ok_or("dockPanel: need `panel`")??;
                let mut command = json!({"command": "window.panel.dock", "panel": p});
                if let Some(anchor) = panel_of("anchor") {
                    command["anchor"] = json!(anchor?);
                    command["zone"] = json!("center");
                }
                if let Some(zone) = params.get("zone") {
                    let zone = zone.as_str().ok_or("zone: center|tab|left|right|top|bottom|above|below")?.to_ascii_lowercase();
                    if command.get("anchor").is_some() || zone != "center" {
                        command["zone"] = json!(zone);
                    }
                }
                if let Some(before) = panel_of("before") {
                    command["before"] = json!(before?);
                }
                let command = crate::dock_command::DockCommand::parse("window.panel.dock", &command)
                    .map_err(|e| format!("dockPanel: zone: center|tab|left|right|top|bottom|above|below ({e})"))?;
                app.run_dock_command(ctx, command).map_err(|e| format!("can't dock {}: {e}", p.title()))?;
                app.show_panel(p);
                return Ok(Value::Null);
            }
        }
    }
    if id == "markers.dialog" {
        // The Composition/Layer Marker dialog (double-click a marker): {layer?, index}.
        let index = params.get("index").and_then(Value::as_u64).ok_or("markers.dialog: need `index`")? as usize;
        let layer = params.get("layer").and_then(Value::as_u64);
        crate::panels::markers_ui::open_dialog(app, crate::panels::markers_ui::MarkerRef { layer, index })?;
        return Ok(json!({"dialog": id}));
    }

    if id == "view.theme.toggle" {
        app.cycle_appearance(ctx);
        return Ok(json!({"appearanceMode": app.session.prefs.appearance.appearance_mode}));
    }
    if let Some(th) = id.strip_prefix("view.theme.") {
        let k = crate::theme::ThemeKind::from_name(th).ok_or("unknown theme")?;
        app.set_theme(ctx, k);
        return Ok(Value::Null);
    }
    if let Some(digit) = id.strip_prefix("timeline.layerNumber") {
        return type_layer_number(app, ctx, digit, now);
    }
    let timing = |app: &mut EffectcraftApp, op: &str| app.session.execute("layer.timing", json!({"op": op})).map_err(|e| e.to_string());
    match id {
        "playback.ramPreview" => {
            app.toggle_play_with(now, effectcraft_engine::preview::PreviewShortcut::Numpad0);
            return Ok(json!({"playing": app.playback.playing}));
        }
        "playback.preview.shiftSpacebar" | "playback.preview.shiftNumpad0" | "playback.preview.altNumpad0" => {
            let sc = effectcraft_engine::preview::PreviewShortcut::parse(id.trim_start_matches("playback.preview.")).ok_or("unknown preview shortcut")?;
            app.toggle_play_with(now, sc);
            return Ok(json!({"playing": app.playback.playing}));
        }
        "playback.stop" => {
            app.stop();
            return Ok(Value::Null);
        }
        // The focused Layer panel has its own magnification; otherwise the Composition viewer.
        "view.fit" if app.ui.focused == PanelKind::Layer => {
            app.ui.layer_zoom = None;
            app.ui.layer_pan = [0.0, 0.0];
            return Ok(Value::Null);
        }
        "view.fit" => {
            app.ui.viewer.zoom = None;
            app.ui.viewer.fit_up_to_100 = false;
            app.ui.viewer.pan = [0.0, 0.0];
            return Ok(Value::Null);
        }
        "timeline.scrollToTime" => app.ui.timeline.scroll_to = Some(crate::state::ScrollTo::Time),
        "timeline.scrollToLayer" => app.ui.timeline.scroll_to = Some(crate::state::ScrollTo::Layer),
        "timeline.parentColumn" => {
            let on = !crate::panels::timeline::column_visible(&app.ui.timeline, "parent");
            crate::panels::timeline::set_column(&mut app.ui.timeline, "parent", on)?;
            return Ok(json!({"parent": on}));
        }
        "view.fitUpTo100" => {
            app.ui.viewer.zoom = None;
            app.ui.viewer.fit_up_to_100 = true;
            app.ui.viewer.pan = [0.0, 0.0];
            return Ok(Value::Null);
        }
        // Shift+, / Shift+.: the previous / next open composition (the viewer's tabs).
        "view.nextItem" | "view.previousItem" => {
            let open = app.session.state.open_comps.clone();
            let Some(i) = app.session.state.active_comp.and_then(|c| open.iter().position(|o| *o == c)) else { return Ok(Value::Null) };
            let step = if id == "view.nextItem" { 1 } else { open.len().saturating_sub(1) };
            let Some(next) = open.get((i + step) % open.len().max(1)).copied().filter(|n| Some(*n) != app.session.state.active_comp) else {
                return Ok(Value::Null);
            };
            return run_engine(app, ctx, "comp.open", json!({"comp": next.0}));
        }
        // \\: between the Composition viewer and the Timeline.
        "window.toggleCompTimeline" => {
            let to = if app.ui.focused == PanelKind::Timeline { crate::panels::viewers::active_panel(app) } else { PanelKind::Timeline };
            app.show_panel(to);
            return Ok(json!({"focused": to.id()}));
        }
        // Alt+Shift+, / Alt+Shift+.: the previous / next tab of the focused panel's group.
        "window.nextPanel" | "window.previousPanel" => {
            let focused = app.ui.focused;
            let group = app.ui.dock.group_of(focused);
            let Some(i) = group.iter().position(|p| *p == focused) else { return Ok(Value::Null) };
            let step = if id == "window.nextPanel" { 1 } else { group.len().saturating_sub(1) };
            if let Some(next) = group.get((i + step) % group.len().max(1)).copied() {
                app.show_panel(next);
            }
            return Ok(json!({"focused": app.ui.focused.id()}));
        }
        // Ctrl+Shift+W: with a viewer or the Timeline active, every open composition closes;
        // any other panel closes itself.
        "window.closeAll" => {
            let focused = app.ui.focused;
            if matches!(focused, PanelKind::Composition | PanelKind::Timeline | PanelKind::Viewer(_)) {
                for c in app.session.state.open_comps.clone() {
                    run_engine(app, ctx, "comp.close", json!({"comp": c.0}))?;
                }
            } else {
                app.close_panel(focused);
            }
            return Ok(Value::Null);
        }
        "view.actualSize" if app.ui.focused == PanelKind::Layer => {
            app.ui.layer_zoom = Some(1.0 / ctx.pixels_per_point());
            app.ui.layer_pan = [0.0, 0.0];
            return Ok(Value::Null);
        }
        "view.actualSize" => {
            app.ui.viewer.zoom = Some(1.0 / ctx.pixels_per_point());
            app.ui.viewer.pan = [0.0, 0.0];
            return Ok(Value::Null);
        }
        "view.safeMargins" => app.ui.viewer.safe_margins = !app.ui.viewer.safe_margins,
        "view.transparencyGrid" => app.ui.viewer.transparency_grid = !app.ui.viewer.transparency_grid,
        "view.fastPreviews" => {
            // With a mode: Fast Previews ▸ Off / Adaptive Resolution / Draft / Fast Draft /
            // Wireframe; without: toggle Draft quality (Settings ▸ Previews).
            if params.get("mode").is_some() {
                return run_engine(app, ctx, "view.fastPreviewMode", params);
            }
            let on = !app.ui.viewer.fast_preview;
            app.set_pref("previews.fastPreviews", json!(on))?;
            app.ui.viewer.fast_preview = on;
        }
        "timeline.zoomIn" | "timeline.zoomOut" => {
            let k = if id == "timeline.zoomIn" { crate::panels::timeline::ZOOM_STEP } else { 1.0 / crate::panels::timeline::ZOOM_STEP };
            crate::panels::timeline::zoom(app, ctx, k);
            return Ok(Value::Null);
        }
        "timeline.zoomFit" => crate::panels::timeline::toggle_fit_zoom(app, ctx),
        "timeline.zoomFrameToggle" => crate::panels::timeline::toggle_frame_zoom(app, ctx),
        "timeline.column" => {
            let col = params.get("column").and_then(Value::as_str).ok_or("timeline.column: need `column`")?;
            let on = params.get("visible").and_then(Value::as_bool).unwrap_or(!crate::panels::timeline::column_visible(&app.ui.timeline, col));
            crate::panels::timeline::set_column(&mut app.ui.timeline, col, on)?;
            let shown: Vec<&str> =
                crate::panels::timeline::COLUMNS.iter().map(|c| c.0).filter(|c| crate::panels::timeline::column_visible(&app.ui.timeline, c)).collect();
            return Ok(json!({"columns": shown}));
        }
        "timeline.columnWidth" => {
            let col = params.get("column").and_then(Value::as_str).ok_or("timeline.columnWidth: need `column`")?;
            let width = match params.get("width") {
                None | Some(Value::Null) => None,
                Some(w) => Some(w.as_f64().ok_or("timeline.columnWidth: `width` must be a number")? as f32),
            };
            let width = crate::panels::timeline::set_column_width(&mut app.ui.timeline, col, width)?;
            return Ok(json!({"column": col, "width": width}));
        }
        "timeline.moveColumn" => {
            let col = params.get("column").and_then(Value::as_str).ok_or("timeline.moveColumn: need `column`")?;
            let before = before_param(&params, "timeline.moveColumn")?;
            crate::panels::timeline::move_column(&mut app.ui.timeline, col, before)?;
            return Ok(json!({"order": crate::panels::timeline::column_order(&app.ui.timeline)}));
        }
        "project.columnWidth" => {
            let col = params.get("column").and_then(Value::as_str).ok_or("project.columnWidth: need `column`")?;
            let width = match params.get("width") {
                None | Some(Value::Null) => None,
                Some(w) => Some(w.as_f64().ok_or("project.columnWidth: `width` must be a number")? as f32),
            };
            let width = crate::panels::project::set_column_width(&mut app.ui, col, width)?;
            return Ok(json!({"column": col, "width": width}));
        }
        "project.moveColumn" => {
            let col = params.get("column").and_then(Value::as_str).ok_or("project.moveColumn: need `column`")?;
            let before = before_param(&params, "project.moveColumn")?;
            crate::panels::project::move_column(&mut app.ui.project_columns, col, before)?;
            return Ok(json!({"order": app.ui.project_columns}));
        }
        "timeline.sourceName" => {
            let tl = &mut app.ui.timeline;
            tl.source_name = params.get("value").and_then(Value::as_bool).unwrap_or(!tl.source_name);
            return Ok(json!({"sourceName": tl.source_name}));
        }
        "flowchart.options" | "flowchart.graph" => return crate::panels::flowchart::command(app, id, &params),
        "timeline.search" => {
            app.ui.timeline.search = params.get("query").and_then(Value::as_str).unwrap_or_default().to_string();
            app.show_panel(PanelKind::Timeline);
        }
        "timeline.graphEditor" => app.ui.timeline.graph_editor = !app.ui.timeline.graph_editor,
        "timeline.switchesModes" => app.ui.timeline.show_modes = !app.ui.timeline.show_modes,
        "timeline.collapseAll" => {
            app.ui.timeline.open_layers.clear();
            app.ui.timeline.open_groups.clear();
            app.ui.timeline.reveal.clear();
            app.ui.timeline.layer_reveal.clear();
        }
        // Ctrl+`: twirl the selected layers open (all closed ones) or closed (all open). From a
        // reveal shortcut's view it opens their full property trees.
        "timeline.twirlSelected" => {
            let sel: Vec<u64> = app.session.state.selected_layers.iter().map(|l| l.0).collect();
            let tl = &mut app.ui.timeline;
            let revealing = sel.iter().any(|l| tl.layer_reveal.contains_key(l));
            tl.reveal.clear();
            for l in &sel {
                tl.layer_reveal.remove(l);
            }
            if !revealing && sel.iter().all(|l| tl.open_layers.contains(l)) {
                for l in &sel {
                    tl.open_layers.remove(l);
                }
            } else {
                tl.open_layers.extend(sel);
            }
        }
        "timeline.workAreaBegin" => return app.session.execute("comp.workArea", json!({"set": "begin"})).map_err(|e| e.to_string()),
        "timeline.workAreaEnd" => return app.session.execute("comp.workArea", json!({"set": "end"})).map_err(|e| e.to_string()),
        "timeline.moveInToTime" => return timing(app, "moveInToTime"),
        "timeline.moveOutToTime" => return timing(app, "moveOutToTime"),
        "timeline.trimInToTime" => return timing(app, "trimInToTime"),
        "timeline.trimOutToTime" => return timing(app, "trimOutToTime"),
        "app.home" => app.ui.start_screen = !app.ui.start_screen,
        "app.newComp" | "comp.new" if no_params(&params) => crate::panels::dialogs::open_new_comp(app),
        "app.compSettings" | "comp.settings" if no_params(&params) => crate::panels::dialogs::open_comp_settings(app)?,
        "app.compSettings" | "comp.settings" if only_comp(&params).is_some() => {
            crate::panels::dialogs::open_comp_settings_for(app, only_comp(&params).ok_or("missing `comp`")?)?
        }
        "app.solidSettings" | "layer.newSolid" if no_params(&params) => crate::panels::dialogs::open_new_solid(app)?,
        "keys.velocity" if no_params(&params) => crate::panels::key_dialogs::open_velocity(app)?,
        "keys.interpolation" if no_params(&params) => crate::panels::key_dialogs::open_interpolation(app)?,
        "layer.timeStretch" if no_params(&params) => crate::panels::key_dialogs::open_time_stretch(app)?,
        _ => {
            if id == "renderQueue.render" {
                if params.get("wait").is_none() {
                    app.show_panel(PanelKind::RenderQueue);
                }
                return run_engine(app, ctx, id, render_params(params));
            }
            if id == "renderQueue.add" {
                let params = selected_comps(app, params);
                let r = app.session.execute(id, params).map_err(|e| e.to_string());
                match &r {
                    Ok(_) => app.show_panel(PanelKind::RenderQueue),
                    Err(e) => app.ui.status = e.clone(),
                }
                return r;
            }
            if let Some(r) = file_dialog(app, id, &params) {
                return r;
            }
            if id == "layer.precompose" && params.get("name").is_none() {
                crate::panels::precomp::open(app, &params)?;
                return Ok(json!({"dialog": id}));
            }
            if crate::panels::dialogs::open_form(app, id, &params) {
                return Ok(json!({"dialog": id}));
            }
            // An effect added to a layer (Effect menu, Last Effect, dropped on a layer) brings
            // up Effect Controls on that layer, as in After Effects.
            if matches!(id, "effect.apply" | "effect.applyLast") {
                let r = run_engine(app, ctx, id, params.clone());
                if let Ok(applied) = &r {
                    crate::panels::effect_controls::reveal_applied(app, &params);
                    crate::panels::effect_controls::choose_files_after_apply(app, applied);
                }
                return r;
            }
            // Enabling time remapping twirls its layers open on Time Remap and its two keys.
            if id == "layer.enableTimeRemap" {
                let r = run_engine(app, ctx, id, params.clone());
                if r.as_ref().is_ok_and(|on| on.as_bool() == Some(true)) {
                    reveal_time_remap(app, &params);
                }
                return r;
            }
            if id == "layer.rename" && params.get("name").is_none() {
                crate::panels::timeline::begin_rename(app, ctx);
                return Ok(Value::Null);
            }
            return run_engine(app, ctx, id, params);
        }
    }
    Ok(Value::Null)
}
