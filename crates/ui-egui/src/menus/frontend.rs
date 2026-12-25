use super::{EffectcraftApp, PanelKind, Resolution, Value, json};

/// Run an engine command and perform the frontend events it emitted right away.
/// Commands that fill the internal clipboard.
const COPY_COMMANDS: &[&str] =
    &["edit.copy", "edit.cut", "edit.copyWithPropertyLinks", "edit.copyWithRelativePropertyLinks", "edit.copyExpressionOnly", "keys.copy", "effect.copy"];

/// Text for the system clipboard: copied keyframes and values as After Effects keyframe text,
/// for other applications (#1908), else a line naming what EffectCraft copied. The system
/// clipboard must hold something: with nothing on it, the windowing layer sends no paste event
/// for Ctrl+V. Paste in EffectCraft uses its own clipboard either way.
pub(super) fn clipboard_text(s: &effectcraft_engine::Session) -> String {
    let st = &s.state;
    if let Some(text) = &st.keyframe_text {
        return text.clone();
    }
    let n = |n: usize, one: &str, many: &str| format!("EffectCraft: {n} {}", if n == 1 { one } else { many });
    if st.clip_is_keys && !st.key_clipboard.is_empty() {
        n(st.key_clipboard.iter().map(|c| c.keys.len()).sum(), "keyframe", "keyframes")
    } else if !st.effect_clipboard.is_empty() {
        n(st.effect_clipboard.len(), "effect", "effects")
    } else if !st.contents_clipboard.is_empty() {
        n(st.contents_clipboard.len(), "shape item", "shape items")
    } else if !st.mask_clipboard.is_empty() {
        n(st.mask_clipboard.len(), "mask", "masks")
    } else if st.link_clipboard.is_some() {
        "EffectCraft: property links".into()
    } else {
        n(st.clipboard.len(), "layer", "layers")
    }
}

/// What a command is checked against for leaving the Home screen: the active composition and
/// the project (its epoch, which a replaced project steps even when its composition has the same
/// id).
type HomeMark = (Option<effectcraft_project::ItemId>, u64);

/// The [`HomeMark`] of the session now.
fn home_mark(app: &EffectcraftApp) -> HomeMark {
    (app.session.active_comp_id(), app.session.script_ui.project_epoch)
}

/// A command that opened a composition (an imported After Effects project, a new or opened
/// project) leaves the Home screen, as the Home screen's own buttons do: it otherwise stayed
/// over the opened project.
fn leave_home_if_opened(app: &mut EffectcraftApp, before: HomeMark, ok: bool) {
    if ok && app.session.active_comp_id().is_some() && home_mark(app) != before {
        app.ui.start_screen = false;
    }
}

/// Runs engine command `id` from a menu, key or the control channel: the status line shows a
/// failure, Copy commands fill the clipboard, the frontend events it queued run, and a command
/// that opened a composition leaves the Home screen.
pub(crate) fn run_engine(app: &mut EffectcraftApp, ctx: &egui::Context, id: &str, params: Value) -> Result<Value, String> {
    // Events already queued belong to earlier invocations (`engine.execute` defers them).
    let queued = app.session.events.len();
    let before = home_mark(app);
    let copies = app.session.copies;
    let mut r = app.session.execute(id, params).map_err(|e| e.to_string());
    if let Err(e) = &r {
        let message = e.clone();
        app.ui.status = message.clone();
        if id == "layer.applyTextPreset" {
            app.push_error_toast(crate::ErrorToast::new([message.as_str()], Some(&message)));
        }
    }
    // A Cut that copied and then refused still replaces the system clipboard: SVG left on it would
    // win over what was just copied at the next Paste.
    if COPY_COMMANDS.contains(&id) && app.session.state.text_edit.is_none() && (r.is_ok() || app.session.copies != copies) {
        ctx.copy_text(clipboard_text(&app.session));
        app.clipboard_copy_frame = Some(ctx.cumulative_frame_nr());
    }
    if let Ok(result) = &r {
        app.report_import_errors(id, result);
        if matches!(id, "paths.pointsFollowNulls" | "layer.create")
            && let Some(warning) = result["warnings"][0].as_str()
        {
            app.say(ctx, crate::i18n::tr(warning).to_string());
        }
        if id == "layer.applyTextPreset"
            && let Some(message) = result.get("warnings").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).next()
        {
            let message = message.to_string();
            app.ui.status = message.clone();
            app.push_error_toast(crate::ErrorToast::new([message.as_str()], Some(&message)));
        }
    }
    // Frontend events below may show the Home screen again (Help ▸ In-App Tutorials).
    leave_home_if_opened(app, before, r.is_ok());
    let events = app.session.drain_events();
    for (index, ev) in events.into_iter().enumerate() {
        match ev {
            effectcraft_engine::Event::Frontend { command, params } => {
                if let Err(e) = frontend(app, ctx, &command, params) {
                    app.ui.status = e.clone();
                    // A frontend-only command's own failure is the command's result (#696: a
                    // workspace save that didn't reach disk reported success). An earlier
                    // invocation's failure only sets the status.
                    if index >= queued && command == id && r.is_ok() {
                        r = Err(e);
                    }
                }
            }
            other => app.session.events.push(other),
        }
    }
    r
}

fn toggle(slot: &mut bool, p: &Value) -> Value {
    *slot = p.get("value").and_then(Value::as_bool).unwrap_or(!*slot);
    json!(*slot)
}

/// Perform a frontend command (from `Event::Frontend`).
pub fn frontend(app: &mut EffectcraftApp, ctx: &egui::Context, id: &str, p: Value) -> Result<Value, String> {
    let now = app.now();
    let v = &mut app.ui.viewer;
    Ok(match id {
        "mediaBrowser.copySourcePath" => {
            let path = p.get("path").and_then(Value::as_str).filter(|path| !path.is_empty()).ok_or("A source path is required")?;
            ctx.copy_text(path.to_string());
            json!({"path": path})
        }
        "effects.copyPresetsFolderPath" => {
            if cfg!(target_arch = "wasm32") {
                return Err("The web app has no local presets folder".into());
            }
            let path = crate::panels::effects_presets::presets_dir().filter(|path| !path.as_os_str().is_empty()).ok_or("No presets folder is configured")?;
            let path = std::path::absolute(path).map_err(|e| format!("Cannot resolve the presets folder path: {e}"))?;
            let path = path.to_str().ok_or("The presets folder path is not valid UTF-8")?;
            ctx.copy_text(path.to_string());
            json!({"path": path})
        }
        "app.checkForUpdates" | "help.checkForUpdates" => {
            crate::updates_ui::check(app);
            Value::Null
        }
        "app.about" => {
            app.dialog = Some(crate::Dialog::About);
            Value::Null
        }
        // Window ▸ <ScriptUI panel>: dock (or bring forward) the panel the script built.
        // Audio scrubbing: one frame of audio at `time` (default the current time).
        "playback.scrubAudio" => {
            let cid = app.session.active_comp_id().ok_or("no composition")?;
            let t = p.get("time").and_then(Value::as_f64).map_or(app.session.time(), effectcraft_engine::time::Tick::from_seconds_f64);
            app.scrub_audio(cid, t, now);
            json!({"playing": app.scrub.is_some()})
        }
        // View ▸ New Viewer.
        "view.newViewer" => json!({"viewer": crate::panels::viewers::new_viewer(app)}),
        // Reveal Layer Source / Reveal Composition: show the Project panel on the item, opening
        // its folders and clearing the search so the row is visible.
        "project.reveal" => {
            let ids: Vec<effectcraft_engine::project::ItemId> = p
                .get("items")
                .and_then(Value::as_array)
                .map(|items| items.iter().filter_map(Value::as_u64).map(effectcraft_engine::project::ItemId).collect())
                .or_else(|| p.get("item").and_then(Value::as_u64).map(|item| vec![effectcraft_engine::project::ItemId(item)]))
                .unwrap_or_default();
            crate::panels::project::reveal(app, ctx, &ids);
            json!({"items": ids.iter().map(|item| item.0).collect::<Vec<_>>()})
        }
        // Run by id (control channel, MCP): the Project panel's selection, whatever has focus.
        "project.deleteWithoutConfirmation" => crate::panels::delete_items::delete_confirmed(app, ctx, json!({}))?,
        // A gradient property's "Edit Gradient…" (the Timeline's value): the Gradient Editor.
        "prop.editGradient" => crate::panels::gradient_editor::open(app, &p)?,
        "window.scriptPanel" => {
            let id = p.get("window").and_then(Value::as_u64).ok_or("no ScriptUI panel window")? as u32;
            app.show_panel(PanelKind::ScriptPanel(id));
            json!({"window": id})
        }
        "layer.style.options" => {
            crate::panels::layer_styles_dialog::open(app, &p)?;
            Value::Null
        }
        "app.settings" => {
            let page = p.get("page").and_then(Value::as_str).unwrap_or("general");
            let agents = [crate::panels::settings::AGENTS_PAGE, "AI Agents"].iter().any(|p| p.eq_ignore_ascii_case(page));
            crate::panels::settings::open(
                app,
                if agents { crate::panels::settings::AGENTS_PAGE } else { effectcraft_engine::prefs::page_id(page).unwrap_or("general") },
            );
            Value::Null
        }
        "app.gpuInfo" => {
            crate::panels::dialogs::info(
                app,
                "GPU Information",
                &format!(
                    "{}Layer cache: {} MB  •  Preview cache: {} MB.",
                    effectcraft_engine::sysinfo::gpu_summary(&app.session),
                    app.session.layer_cache.budget() >> 20,
                    app.frames.budget() >> 20
                ),
            );
            Value::Null
        }
        "app.hide" | "app.hideOthers" | "app.showAll" => {
            // The desktop app asks macOS (NSApplication hide / hideOtherApplications /
            // unhideAllApplications); elsewhere Hide minimizes and the others don't apply.
            if app.hooks.app_action.as_ref().is_some_and(|f| f(id)) {
                return Ok(Value::Null);
            }
            match id {
                "app.hide" => ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true)),
                _ => return Err(format!("`{id}` is only available on macOS")),
            }
            Value::Null
        }
        "app.quit" => {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            Value::Null
        }
        "app.commandPalette" => {
            app.dialog_state.palette_query = p.get("query").and_then(Value::as_str).unwrap_or_default().to_string();
            app.dialog_state.palette_sel = 0;
            app.dialog_state.palette_focus_on_open = true;
            if app.dialog != Some(crate::Dialog::CommandPalette) {
                app.dialog_state.palette_return_focus = ctx.memory(|m| m.focused());
            }
            app.dialog_state.palette_pointer =
                app.session.prefs.appearance.quick_apply_at_pointer.then(|| ctx.pointer_hover_pos().unwrap_or_else(|| ctx.content_rect().center()));
            app.dialog = Some(crate::Dialog::CommandPalette);
            Value::Null
        }
        "app.keyboardShortcuts" => {
            crate::panels::shortcut_editor::open(app);
            Value::Null
        }
        "app.templates" => {
            let kind = p.get("kind").and_then(Value::as_str).unwrap_or("renderSettings");
            crate::panels::rq_templates::open(app, ctx, kind);
            Value::Null
        }
        "renderQueue.notify" => {
            // Render finished with Notify on: a toast, the dock/taskbar attention request, and the
            // host's system sound (the desktop app handles `renderQueue.notify`).
            let msg = p.get("message").and_then(Value::as_str).unwrap_or("Render finished").to_string();
            app.toast = Some((msg, now));
            ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(egui::UserAttentionType::Informational));
            if let Some(f) = app.hooks.app_action.as_ref() {
                f("renderQueue.notify");
            }
            Value::Null
        }
        "app.find" => {
            if let Some(status) = p.get("status").and_then(Value::as_str) {
                app.ui.project_status = match status {
                    "all" => crate::state::ProjectStatus::All,
                    "available" => crate::state::ProjectStatus::Available,
                    "missing" => crate::state::ProjectStatus::Missing,
                    _ => return Err("status must be all, available or missing".into()),
                };
            }
            if let Some(q) = p.get("query").and_then(Value::as_str) {
                app.ui.project_search = q.to_string();
            }
            app.show_panel(PanelKind::Project);
            Value::Null
        }
        "playback.toggle" => {
            // The play button and Spacebar: `{shortcut?}` picks which Preview panel shortcut's
            // options to play with (default Spacebar).
            let sc = match p.get("shortcut").and_then(Value::as_str) {
                Some(k) => effectcraft_engine::preview::PreviewShortcut::parse(k).ok_or_else(|| format!("unknown preview shortcut `{k}`"))?,
                None => effectcraft_engine::preview::PreviewShortcut::Spacebar,
            };
            app.toggle_play_with(now, sc);
            json!({"playing": app.playback.playing, "shortcut": sc.id()})
        }
        "playback.cacheWhenIdle" => {
            let r = toggle(&mut app.ui.cache_when_idle, &p);
            app.set_pref("previews.cacheFramesWhenIdle", r.clone())?;
            r
        }
        "playback.audio" => {
            // Include Audio of the shortcut shown in the Preview panel.
            let mut on = app.session.prefs.preview.active().include_audio;
            let r = toggle(&mut on, &p);
            app.session.execute("playback.settings.set", json!({"includeAudio": on})).map_err(|e| e.to_string())?;
            if !on {
                app.audio = None;
            }
            r
        }
        // Zoom In / Zoom Out act on the focused viewer: the Layer panel when it has focus, else
        // the Composition viewer.
        "view.zoomIn" | "view.zoomOut" if app.ui.focused == PanelKind::Layer => {
            let cur = app.ui.layer_zoom.unwrap_or_else(|| crate::panels::layer_panel::last_fit(ctx));
            // The Layer panel zooms in points (pixels-per-point 1).
            let next = zoom_step(cur, 1.0, id == "view.zoomIn");
            app.ui.layer_zoom = Some(next);
            json!({"zoom": next, "panel": "layer"})
        }
        "view.zoomIn" | "view.zoomOut" => {
            let ppp = ctx.pixels_per_point();
            let cur = v.zoom.unwrap_or_else(|| crate::panels::viewer::last_fit(ctx));
            let next = zoom_step(cur, ppp, id == "view.zoomIn");
            v.zoom = Some(next);
            json!({"zoom": next})
        }
        // View ▸ Resolution ▸ Custom without a factor (the engine sets the comp's resolution).
        "view.res.custom" => {
            let cur = match app.viewer_res() {
                Resolution::Custom(n) => f64::from(n),
                _ => 2.0,
            };
            crate::panels::dialogs::form(
                app,
                "Custom Resolution",
                "view.res.custom",
                json!({}),
                vec![crate::panels::dialogs::Field::num("factor", "Render every n-th pixel", cur)],
            );
            Value::Null
        }
        "view.rulers" => toggle(&mut v.rulers, &p),
        "view.guides" => toggle(&mut v.guides, &p),
        "view.snapToGuides" => toggle(&mut v.snap_guides, &p),
        "view.lockGuides" => toggle(&mut v.lock_guides, &p),
        "view.grid" => toggle(&mut v.grid, &p),
        "view.snapToGrid" => toggle(&mut v.snap_grid, &p),
        "view.layerControls" => toggle(&mut v.show_layer_controls, &p),
        "view.options" => {
            app.dialog = Some(crate::Dialog::ViewOptions);
            Value::Null
        }
        "view.panelBackground" => {
            if p.get("pick").and_then(Value::as_bool) == Some(true) {
                let [r, g, b] = v.custom_pasteboard;
                crate::panels::dialogs::form(
                    app,
                    "Panel Background Color",
                    "view.panelBackground",
                    json!({}),
                    vec![crate::panels::dialogs::Field::text("color", "Color (#rrggbb)", &format!("#{r:02x}{g:02x}{b:02x}"))],
                );
                return Ok(Value::Null);
            }
            let c = p.get("color").and_then(Value::as_str).unwrap_or("mediumGray");
            v.pasteboard = match c {
                "black" => Some([0, 0, 0]),
                "darkGray" => Some([0x2a, 0x2a, 0x2a]),
                "mediumGray" => None,
                "lightGray" => Some([0xb4, 0xb4, 0xb4]),
                "white" => Some([0xff, 0xff, 0xff]),
                "custom" => Some(v.custom_pasteboard),
                hex => {
                    let c = effectcraft_engine::color::Rgba::from_hex(hex).ok_or_else(|| format!("unknown colour `{hex}`"))?;
                    let rgb = [(c.r * 255.0).round() as u8, (c.g * 255.0).round() as u8, (c.b * 255.0).round() as u8];
                    v.custom_pasteboard = rgb;
                    Some(rgb)
                }
            };
            Value::Null
        }
        // Ctrl+\ / Cmd+\, as in After Effects (#336): `{maximized}`, the window's new state.
        "window.maximizeApp" => {
            let maximized = !ctx.input(|i| i.viewport().maximized.unwrap_or(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(maximized));
            json!({"maximized": maximized})
        }
        "view.fullScreen" => {
            let full = ctx.input(|i| i.viewport().fullscreen.unwrap_or(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(!full));
            json!(!full)
        }
        "window.panel" => {
            let name = p.get("panel").and_then(Value::as_str).unwrap_or_default();
            if name.eq_ignore_ascii_case("tools") {
                app.ui.status = "The Tools panel is the toolbar in the header".into();
                return Ok(Value::Null);
            }
            let panel = PanelKind::from_name(name).ok_or_else(|| format!("unknown panel `{name}`"))?;
            app.show_panel(panel);
            Value::Null
        }
        "window.workspace" => {
            let want = p.get("name").and_then(Value::as_str).unwrap_or("Default").to_ascii_lowercase().replace(' ', "");
            let name = app
                .workspace_names()
                .into_iter()
                .find(|w| w.to_ascii_lowercase().replace(' ', "") == want)
                .ok_or_else(|| format!("unknown workspace `{want}`"))?;
            app.set_workspace(&name);
            json!({"workspace": name})
        }
        "window.resetWorkspace" => {
            let name = app.ui.workspace.clone();
            app.set_workspace(&name);
            Value::Null
        }
        "window.saveWorkspace" => {
            let name = app.ui.workspace.clone();
            app.ui.saved_workspaces.insert(name.clone(), app.ui.dock.clone());
            app.store_saved_workspaces()?;
            json!({"workspace": name})
        }
        "window.saveWorkspaceAs" => {
            let Some(name) = p.get("name").and_then(Value::as_str).map(str::trim).filter(|n| !n.is_empty()).map(str::to_string) else {
                crate::panels::dialogs::form(
                    app,
                    "New Workspace",
                    "window.saveWorkspaceAs",
                    json!({}),
                    vec![crate::panels::dialogs::Field::text("name", "Name", "Untitled Workspace")],
                );
                return Ok(Value::Null);
            };
            app.ui.saved_workspaces.insert(name.clone(), app.ui.dock.clone());
            if !app.ui.workspace_order.is_empty() && !app.ui.workspace_order.contains(&name) {
                app.ui.workspace_order.push(name.clone());
            }
            app.ui.workspace = name.clone();
            app.store_saved_workspaces()?;
            json!({"workspace": name})
        }
        "window.editWorkspaces" => edit_workspaces(app, &p)?,
        "view.lookAt" => {
            let r: Vec<f64> = p.get("rect").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_f64).collect()).unwrap_or_default();
            if r.len() == 4 {
                let map: Option<crate::panels::viewer::ViewerMap> = ctx.data(|d| d.get_temp(egui::Id::unique("viewer-map")));
                if let Some(m) = map {
                    let (rw, rh) = (((r[2] - r[0]) as f32).max(1.0), ((r[3] - r[1]) as f32).max(1.0));
                    let zoom = ((m.area.width() - 40.0) / rw).min((m.area.height() - 40.0) / rh).clamp(0.015, 32.0);
                    let rc = [(r[0] + r[2]) as f32 / 2.0, (r[1] + r[3]) as f32 / 2.0];
                    let v = &mut app.ui.viewer;
                    v.zoom = Some(zoom);
                    v.pan = [m.comp[0] * zoom / 2.0 - rc[0] * zoom, m.comp[1] * zoom / 2.0 - rc[1] * zoom];
                }
            }
            Value::Null
        }
        "comp.flowchart" => {
            // Chart the active comp; Layer ▸ Reveal ▸ Reveal Layer in Project Flowchart shows
            // layers and selects the layer's node.
            app.ui.flowchart.root = app.session.active_comp_id().map(|c| c.0);
            if let (Some(c), Some(l)) = (app.session.active_comp_id(), app.session.state.selected_layers.first()) {
                app.ui.flowchart.layers = true;
                app.ui.flowchart.selected = Some(format!("layer:{}:{}", c.0, l.0));
            }
            app.show_panel(PanelKind::Flowchart);
            Value::Null
        }
        "comp.miniFlowchart" => {
            // Tab toggles it (After Effects), centred on the pointer over the active panel, else
            // on that panel.
            if app.ui.mini_flowchart.is_some() {
                crate::panels::precomp::close_mini(app, ctx);
            } else {
                let panel = app.dock_rects.iter().rev().find(|(k, _)| *k == app.ui.focused).map(|(_, r)| *r);
                let at = match (ctx.input(|i| i.pointer.hover_pos()), panel) {
                    (Some(p), Some(r)) if r.contains(p) => p,
                    (_, Some(r)) => r.center(),
                    (Some(p), None) => p,
                    (None, None) => ctx.content_rect().center(),
                };
                crate::panels::precomp::open_mini(app, [at.x, at.y], false);
            }
            Value::Null
        }
        "track.editTargetDialog" => {
            crate::panels::tracker::open_target(app)?;
            Value::Null
        }
        "track.optionsDialog" => {
            crate::panels::tracker::open_options(app)?;
            Value::Null
        }
        "layer.openLayer" => {
            let id = p.get("layer").and_then(Value::as_u64).or_else(|| app.session.state.selected_layers.first().map(|l| l.0));
            // Another layer opens at Fit.
            if id != app.ui.layer_panel {
                app.ui.layer_zoom = None;
                app.ui.layer_pan = [0.0, 0.0];
            }
            app.ui.layer_panel = id;
            app.ui.layer_view = None;
            app.show_panel(PanelKind::Layer);
            Value::Null
        }
        "app.confirmExecute" => {
            // Settings ▸ Scripting ▸ Warn User When Executing Files.
            let path = p.get("path").and_then(Value::as_str).unwrap_or_default().to_string();
            crate::panels::forms::form(
                app,
                "A script wants to open a file",
                "file.executeFile",
                json!({"path": path, "confirmed": true}),
                vec![crate::panels::forms::Field::text("path", "Open", &path)],
            );
            Value::Null
        }
        "app.showReport" => {
            let title = p.get("title").and_then(Value::as_str).unwrap_or("Report").to_string();
            let text = p.get("text").and_then(Value::as_str).unwrap_or_default().to_string();
            crate::panels::dialogs::info(app, &title, &text);
            Value::Null
        }
        "window.assignWorkspaceShortcut" => {
            let mut q = p.clone();
            q["workspace"] = json!(app.ui.workspace);
            return run_engine(app, ctx, "window.assignWorkspaceShortcut", q);
        }
        "file.interpretFootage" => {
            // A background import finishing while another dialog waits (the After Effects losses
            // prompt of the same drop) does not replace it: that dialog's work would be lost. The
            // footage keeps the default interpretation; the note says where to change it.
            if app.dialog.is_some() {
                app.ui.status =
                    crate::i18n::tr("Imported footage has an unlabeled alpha channel: choose how to interpret it in File ▸ Interpret Footage ▸ Main…")
                        .to_string();
                return Ok(Value::Null);
            }
            // Import ▸ Interpret Unlabeled Alpha As: Ask User.
            if let Some(i) = p.get("item").and_then(Value::as_u64) {
                app.session.state.project_selection = vec![effectcraft_engine::project::ItemId(i)];
            }
            crate::panels::dialogs::open_form(app, "file.interpretFootage", &json!({}));
            Value::Null
        }
        // Help ▸ In-App Tutorials: the Home screen's Learn tab.
        "help.inAppTutorials" => {
            app.ui.start_screen = true;
            app.ui.home_learn = true;
            app.ui.home_templates = false;
            Value::Null
        }
        // File ▸ New ▸ New Project from Template…: the Home screen's Templates tab.
        "file.newFromTemplate" => {
            app.ui.start_screen = true;
            app.ui.home_learn = false;
            app.ui.home_templates = true;
            Value::Null
        }
        "effect.manage" => {
            app.show_panel(PanelKind::EffectsPresets);
            Value::Null
        }
        "anim.browsePresets" => {
            app.ui.effects_search.clear();
            app.ui.effects_view.presets = true;
            app.ui.effects_open.insert("presets".into());
            ctx.data_mut(|data| data.insert_temp(egui::Id::unique(crate::panels::effects_presets::REVEAL_PRESETS_ID), true));
            app.show_panel(PanelKind::EffectsPresets);
            Value::Null
        }
        "timeline.revealMask" => {
            let id = |key: &str| p.get(key).and_then(Value::as_u64).ok_or_else(|| format!("timeline.revealMask: need `{key}` as an unsigned integer"));
            let (comp, layer, mask, epoch) = (id("comp")?, id("layer")?, id("mask")?, id("projectEpoch")?);
            if epoch != app.session.script_ui.project_epoch || app.session.active_comp_id().map(|c| c.0) != Some(comp) {
                return Ok(json!({"revealed": false}));
            }
            let masks = app.session.active_comp().and_then(|c| c.layer(effectcraft_engine::project::LayerId(layer))).and_then(|l| l.masks());
            let Some(masks) = masks.filter(|m| m.groups().any(|g| g.uid == mask && matches!(g.kind, effectcraft_engine::project::GroupKind::Mask { .. })))
            else {
                return Ok(json!({"revealed": false}));
            };
            let masks_uid = masks.uid;
            let tl = &mut app.ui.timeline;
            tl.open_layers.insert(layer);
            tl.open_groups.extend([masks_uid, mask]);
            // Add to a shortcut's existing reveal without changing the last pressed shortcut.
            if let Some(kinds) = tl.layer_reveal.get_mut(&layer).filter(|k| !k.is_empty()) {
                tl.reveal_props.insert(mask);
                if !kinds.iter().any(|k| k == "props") {
                    kinds.push("props".into());
                }
            }
            json!({"revealed": true})
        }
        "timeline.revealProps" => {
            use std::collections::{BTreeMap, BTreeSet};

            let modified = p.get("kind").and_then(Value::as_str) == Some("modified");
            let mut by_layer = BTreeMap::<u64, BTreeSet<u64>>::new();
            let mut found = vec![];
            for entry in p.get("props").and_then(Value::as_array).into_iter().flatten() {
                let prop = entry.get("prop").and_then(Value::as_u64);
                found.extend(prop);
                if let Some(layer) = entry.get("layer").and_then(Value::as_u64) {
                    by_layer.entry(layer).or_default().extend(prop);
                }
            }
            // Layers with no matches close. Layers outside the command's targets keep their picks.
            let targets: BTreeSet<u64> = match p.get("layers").and_then(Value::as_array) {
                Some(layers) => layers.iter().filter_map(Value::as_u64).collect(),
                None => by_layer.keys().copied().collect(),
            };
            let (shown, hidden): (Vec<u64>, Vec<u64>) = targets.iter().copied().partition(|id| by_layer.contains_key(id));
            for id in &hidden {
                by_layer.entry(*id).or_default();
            }
            let comp = app.session.active_comp_arc();
            let tl = &mut app.ui.timeline;
            let mut shape_contents = false;
            for (id, picked) in by_layer {
                let Some(layer) = comp.as_ref().and_then(|c| c.layer(effectcraft_engine::project::LayerId(id))) else { continue };
                let previous = targets.contains(&id).then_some(&mut tl.reveal_props);
                let groups = crate::panels::timeline::reveal_group_paths(layer, modified, &[], previous, |node| picked.contains(&node.uid()));
                shape_contents |= layer.props.sub("contents").is_some_and(|g| groups.contains(&g.uid));
                tl.open_groups.extend(groups);
            }
            tl.reveal_props.extend(found.iter().copied());
            tl.apply_reveal(&hidden, vec![]);
            if !shown.is_empty() {
                let mut kinds = vec!["props".into()];
                if shape_contents {
                    kinds.push("shapeContents".into());
                }
                tl.apply_reveal(&shown, kinds);
            }
            json!({"revealed": found.len()})
        }
        _ => return Err(format!("`{id}` is not a frontend command")),
    })
}

/// Commands that need a file or folder path: ask the host's file dialog when `params` lacks one.
pub(super) fn file_dialog(app: &mut EffectcraftApp, id: &str, params: &Value) -> Option<Result<Value, String>> {
    file_dialog_with_presets(app, id, params, crate::panels::effects_presets::presets_dir)
}

/// [`file_dialog`], with the presets folder that Save Animation Preset starts in from
/// `presets_dir`, read only when that dialog is shown (tests pass a temporary folder).
pub(super) fn file_dialog_with_presets(
    app: &mut EffectcraftApp,
    id: &str,
    params: &Value,
    presets_dir: impl FnOnce() -> Option<std::path::PathBuf>,
) -> Option<Result<Value, String>> {
    enum Ask {
        Folder,
        /// Footage, or a file with one of these extensions.
        Import(&'static [&'static str]),
        OpenProject,
        Save(std::borrow::Cow<'static, str>),
        /// Save Animation Preset: its default is in the presets folder, which making it creates.
        SavePreset,
        Open(&'static [&'static str]),
        /// A movie, or a file with one of these extensions.
        OpenFootage(&'static [&'static str]),
    }
    // Save As, Save a Copy and Save a Copy As XML start from the open project's file, in its
    // folder, as After Effects does (#2788); an untitled project starts from Untitled Project.
    // Save a Copy adds ` copy` (`suffix`): it never writes over the open project's file.
    let project_as = |suffix: &str, ext: &str| -> std::borrow::Cow<'static, str> {
        let Some(path) = app.session.path.as_deref().map(std::path::Path::new) else { return format!("Untitled Project{suffix}.{ext}").into() };
        let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "Untitled Project".into());
        path.with_file_name(format!("{stem}{suffix}.{ext}")).to_string_lossy().into_owned().into()
    };
    // The command already names its file or folder: no dialog.
    let given = |key: &str| ["path", "paths", "steps", "preset"].into_iter().chain([key]).any(|k| params.get(k).is_some());
    let (key, ask) = match id {
        // Projects too, as After Effects' File… takes an .aep: they import as projects
        // (`run_with_picked`, and `file.import` for EffectCraft projects).
        "file.import" | "file.importMultiple" => ("paths", Ask::Import(&["aep", "aepx", "ecproj", "ecprojx"])),
        "file.open" => ("path", Ask::OpenProject),
        "file.save" if app.session.path.is_none() => ("path", Ask::Save(project_as("", "ecproj"))),
        "file.saveAs" => ("path", Ask::Save(project_as("", "ecproj"))),
        "file.saveCopy" => ("path", Ask::Save(project_as(" copy", "ecproj"))),
        "comp.saveFrameAs" => ("path", Ask::Save("Frame.png".into())),
        "comp.saveFrameAsPsd" => ("path", Ask::Save("Frame.psd".into())),
        "comp.saveFrameAsExr" => ("path", Ask::Save("Frame.exr".into())),
        "file.watchFolder" if params.get("stop").is_none() => ("folder", Ask::Save("Watch Folder".into())),
        // Making the default creates the presets folder, so it waits until a dialog is shown.
        "anim.savePreset" if !given("path") => ("path", Ask::SavePreset),
        "anim.applyPreset" => ("path", Ask::Open(&["ecpreset", "json"])),
        "view.exportGuides" => ("path", Ask::Save("Guides.json".into())),
        "view.importGuides" => ("path", Ask::Open(&["json"])),
        "camera.exportBlender" => ("path", Ask::Save("Tracked Scene.py".into())),
        "file.exportLottie" => ("path", Ask::Save("Animation.json".into())),
        "file.exportAep" => ("path", Ask::Save("Project.aep".into())),
        "file.importLottie" => ("path", Ask::Open(&["json", "lottie"])),
        "file.importAep" => ("path", Ask::Open(&["aep", "aepx"])),
        "file.importProject" => ("path", Ask::Open(&["ecproj", "ecprojx"])),
        "file.importTimeline" => ("path", Ask::Open(&["xml", "fcpxml", "otio", "edl", "aaf", "omf"])),
        "render.saveCurrentPreview" => ("path", Ask::Save("Preview.mp4".into())),
        "file.runScript" if params.get("name").is_none() && params.get("recent").is_none() => ("path", Ask::Open(&["jsx", "js", "jsonl", "json", "txt"])),
        "file.installScript" | "file.installScriptUIPanel" => ("path", Ask::Open(&["jsx", "js"])),
        "effect.plugins.load" if params.get("folder").is_none() => ("path", Ask::Open(&["wasm", "wat"])),
        "effect.plugins.install" if params.get("bundle").is_some() => ("folder", Ask::Folder),
        "effect.plugins.install" if params.get("folder").is_none() && params.get("path").is_none() => ("path", Ask::Open(&["wasm"])),
        "effect.helpers.load" => ("path", Ask::Folder),
        "file.replaceFootage" => ("path", Ask::Import(&[])),
        "file.relinkFootage" => ("folder", Ask::Folder),
        "file.collectFiles" => ("folder", Ask::Save("Collected Files".into())),
        // An open XML project gets ` copy` too: the copy never writes over the open file.
        "file.saveCopyAsXml" => {
            let xml = app.session.path.as_deref().and_then(|p| std::path::Path::new(p).extension()).is_some_and(|e| e.eq_ignore_ascii_case("ecprojx"));
            ("path", Ask::Save(project_as(if xml { " copy" } else { "" }, "ecprojx")))
        }
        "keys.rpfCameraImport" => ("path", Ask::Open(&["json", "csv", "txt"])),
        "essential.exportTemplate" => ("path", Ask::Save("Template.ectemplate".into())),
        "essential.importTemplate" => ("path", Ask::Open(&["ectemplate"])),
        "file.setProxy" => ("path", Ask::OpenFootage(&["png", "jpg", "jpeg", "gif", "webp", "tif", "tiff", "bmp", "tga", "exr"])),
        _ => return None,
    };
    if given(key) {
        return None;
    }
    // File ▸ Import ▸ File… and Multiple Files…: the import file browser, with the sequence
    // options under its file list (`panels::import_dialog`), where the host has one.
    if matches!(id, "file.import" | "file.importMultiple") && crate::panels::import_dialog::open(app, id, params) {
        return Some(Ok(json!({"dialog": id})));
    }
    // Importable files besides movies.
    const MEDIA: &[&str] = &[
        "png", "jpg", "jpeg", "gif", "webp", "tif", "tiff", "bmp", "exr", "dpx", "cin", "wav", "aif", "aiff", "mp3", "flac", "ogg", "opus", "svg", "pdf", "ai",
        "eps", "epsf", "epsi", "psd", "psb", "pcraft", "tga", "hdr", "gltf", "glb", "obj", "stl", "fbx", "json", "csv", "tsv",
    ];
    // VectorCraft documents, read through the PDF they carry.
    let media = [MEDIA, &["vectorcraft"]].concat();
    let footage = |more: &[&'static str]| effectcraft_project::VIDEO_EXTENSIONS.iter().chain(more).copied().collect::<Vec<_>>();
    let importable = |more: &[&'static str]| footage(&media).into_iter().chain(more.iter().copied()).collect::<Vec<_>>();
    // A host whose blocking dialogs are unsafe inside this frame shows the dialog without
    // blocking — macOS: the nested event loop re-entered winit's handler on a drag over the
    // window and aborted the app (#511); Linux: the desktop portal's answer never gets pumped,
    // so the compositor marks the window as not responding (#1275) — and the command continues
    // when the answer arrives.
    if let Some(spawn) = app.hooks.file_dialog_async.as_ref() {
        let request = match ask {
            Ask::Folder => crate::FileDialog::Folder,
            Ask::Import(more) => crate::FileDialog::Open { exts: importable(more).iter().map(|e| e.to_string()).collect(), many: key == "paths" },
            Ask::OpenProject => crate::FileDialog::OpenProject,
            Ask::Open(exts) => crate::FileDialog::Open { exts: exts.iter().map(|e| e.to_string()).collect(), many: false },
            Ask::OpenFootage(more) => crate::FileDialog::Open { exts: footage(more).iter().map(|e| e.to_string()).collect(), many: false },
            Ask::Save(default) => crate::FileDialog::save(&default),
            Ask::SavePreset => crate::FileDialog::save(&preset_save_default(presets_dir().as_deref())),
        };
        let tx = app.dialog_answers.0.clone();
        let answer = crate::DialogAnswer { command: id.to_string(), key, params: params.clone(), paths: Ok(Vec::new()) };
        app.file_dialogs.opened();
        spawn(
            request,
            Box::new(move |paths| {
                let _ = tx.send(crate::DialogAnswer { paths, ..answer });
            }),
        );
        return Some(Ok(json!({"dialog": id})));
    }
    let picked: Option<Value> = match ask {
        Ask::Folder => {
            let Some(f) = app.hooks.pick_folder.as_ref() else { return Some(Err("no folder dialog available (pass `folder`)".into())) };
            f().map(Value::from)
        }
        Ask::Import(more) => {
            let Some(f) = app.hooks.pick_files.as_ref() else { return Some(Err("no file dialog available (pass `paths`)".into())) };
            picked_value(key, f(&importable(more)))
        }
        Ask::OpenProject => {
            let Some(f) = app.hooks.pick_open_project.as_ref() else { return Some(Err("no file dialog available (pass `path`)".into())) };
            f().map(|s| json!(s))
        }
        Ask::Open(exts) => {
            let Some(f) = app.hooks.pick_files.as_ref() else { return Some(Err("no file dialog available (pass `path`)".into())) };
            f(exts).first().map(|s| json!(s))
        }
        Ask::OpenFootage(more) => {
            let Some(f) = app.hooks.pick_files.as_ref() else { return Some(Err("no file dialog available (pass `path`)".into())) };
            f(&footage(more)).first().map(|s| json!(s))
        }
        Ask::Save(default) => {
            let Some(picked) = app.hooks.save_dialog(&default) else { return Some(Err("no file dialog available (pass `path`)".into())) };
            picked.map(|s| json!(s))
        }
        Ask::SavePreset => {
            // The presets folder is made only for a host that can show the dialog.
            if app.hooks.pick_save_file.is_none() && app.hooks.pick_save.is_none() {
                return Some(Err("no file dialog available (pass `path`)".into()));
            }
            let default = preset_save_default(presets_dir().as_deref());
            let Some(picked) = app.hooks.save_dialog(&default) else { return Some(Err("no file dialog available (pass `path`)".into())) };
            picked.map(|s| json!(s))
        }
    };
    let Some(v) = picked else { return Some(Ok(Value::Null)) };
    Some(run_with_picked(app, id, key, params, v))
}

/// Where Animation ▸ Save Animation Preset's dialog starts: in `dir`, the presets folder that
/// Effects & Presets lists, created first when it is missing, so the dialog opens there and the
/// saved preset shows up in the panel (#3347). Without a usable folder (none configured, the web,
/// or it cannot be created) the dialog gets only the file name, as before.
pub(super) fn preset_save_default(dir: Option<&std::path::Path>) -> std::borrow::Cow<'static, str> {
    const NAME: &str = "Preset.ecpreset";
    let Some(dir) = dir.filter(|d| !d.as_os_str().is_empty() && !cfg!(target_arch = "wasm32")) else { return NAME.into() };
    // A relative `EC_PRESETS_DIR` names the same folder the panel scans and the dialog opens.
    let dir = std::path::absolute(dir).unwrap_or_else(|_| dir.to_path_buf());
    match std::fs::create_dir_all(&dir) {
        Ok(()) => dir.join(NAME).to_string_lossy().into_owned().into(),
        Err(e) => {
            log::warn!("cannot create the presets folder {}: {e}", dir.display());
            NAME.into()
        }
    }
}

/// The dialog's answer as the command's `key` parameter (`None`: cancelled).
fn picked_value(key: &str, paths: Vec<String>) -> Option<Value> {
    match (paths.is_empty(), key) {
        (true, _) => None,
        (false, "paths") => Some(json!(paths)),
        (false, _) => paths.into_iter().next().map(Value::from),
    }
}

/// A file dialog shown without blocking ([`crate::Hooks::file_dialog_async`]) answered: run its
/// command with the picked path (nothing when it was cancelled). A dialog that couldn't open
/// says why in the status line, and the command doesn't run (#3084).
pub(crate) fn dialog_answered(app: &mut EffectcraftApp, answer: crate::DialogAnswer) {
    let paths = match answer.paths {
        Ok(paths) => paths,
        // The host logged it.
        Err(e) => {
            app.ui.status = e;
            return;
        }
    };
    let Some(v) = picked_value(answer.key, paths) else { return };
    match run_with_picked(app, &answer.command, answer.key, &answer.params, v) {
        Ok(result) => show_command_result_errors(app, &answer.command, &result),
        Err(e) => app.ui.status = e,
    }
}

/// A successful command can still report per-item problems in an `errors` array (Effect ▸
/// Install Effect Plug-in Bundle does): show a short, readable report in the status line,
/// without turning the success into an error. The full structured array stays in the result
/// for scripts; the status line is single-line and short-lived, so it lists the first few
/// problems and counts the rest instead of printing raw JSON.
pub(crate) fn show_result_errors(app: &mut EffectcraftApp, result: &Value) {
    let Some(errors) = result.get("errors").and_then(Value::as_array).filter(|e| !e.is_empty()) else { return };
    let parts: Vec<String> = errors
        .iter()
        .map(|e| match (e.get("file").and_then(Value::as_str), e.get("error").and_then(Value::as_str)) {
            (Some(file), Some(error)) => format!("{file}: {error}"),
            (_, Some(error)) => error.to_string(),
            // A plain message (`file.import`'s errors) reads as itself, not as quoted JSON.
            _ => e.as_str().map_or_else(|| e.to_string(), str::to_string),
        })
        .collect();
    let mut msg = parts.iter().take(3).cloned().collect::<Vec<_>>().join("; ");
    if parts.len() > 3 {
        msg.push_str(&format!("; +{} more", parts.len() - 3));
    }
    app.ui.status = msg;
}

/// [`show_result_errors`] for the result of command `id`. An import has already queued its
/// details with the shorter status `report_import_errors` set; this status reports the same
/// errors in its place, so the details move to it and dismissing it still acknowledges them.
pub(crate) fn show_command_result_errors(app: &mut EffectcraftApp, id: &str, result: &Value) {
    show_result_errors_after_import(app, matches!(id, "file.import" | "file.importMultiple"), result);
}

/// [`show_result_errors`]; when `reported` is set, `report_import_errors` has just queued the
/// details of the import whose result this is, last, with the status shown before this call.
fn show_result_errors_after_import(app: &mut EffectcraftApp, reported: bool, result: &Value) {
    let previous = app.ui.status.clone();
    show_result_errors(app, result);
    if reported
        && app.ui.status != previous
        && let Some(toast) = app.error_toasts.back_mut().filter(|toast| toast.reported_by(&previous))
    {
        app.ui.status = crate::ErrorToast::bounded_text([app.ui.status.as_str()]);
        toast.restate(&app.ui.status);
    }
}

/// The import file browser's Import (`panels::import_dialog`): run `file.import` or
/// `file.importMultiple` (`id`) with `params` and the picked `paths`, as a pick in the system
/// dialog does: After Effects projects first, Photoshop files asking how to import, the rest in
/// the background. `params` carries the sequence options, so no second dialog asks about them.
pub(crate) fn import_picked(app: &mut EffectcraftApp, id: &str, params: &Value, paths: Vec<String>) {
    if paths.is_empty() {
        return;
    }
    match run_with_picked(app, id, "paths", params, json!(paths)) {
        Ok(result) => show_command_result_errors(app, id, &result),
        Err(e) => app.ui.status = e,
    }
}

/// Run command `id` with the path picked for it in parameter `key`.
fn run_with_picked(app: &mut EffectcraftApp, id: &str, key: &str, params: &Value, v: Value) -> Result<Value, String> {
    if matches!(id, "file.import" | "file.importMultiple")
        && let Some(picked) = v.as_array()
        && picked.iter().filter_map(Value::as_str).any(effectcraft_engine::commands::is_aep_path)
    {
        let (aep, rest): (Vec<String>, Vec<String>) =
            picked.iter().filter_map(Value::as_str).map(str::to_string).partition(|p| effectcraft_engine::commands::is_aep_path(p));
        return import_picked_with_aep(app, id, key, params, aep, rest);
    }
    let mut p = params.as_object().cloned().unwrap_or_default();
    p.insert(key.to_string(), v);
    // Picked files import in the background, with the Importing card showing progress (#270).
    if matches!(id, "file.import" | "file.importMultiple") {
        p.insert("background".into(), Value::Bool(true));
    }
    // Photoshop files ask how to import them first; numbered stills whether to import them as an
    // image sequence, and to replace footage with one (#5198). Not while the losses prompt of an
    // After Effects project picked with them shows: one dialog at a time, so they import with the
    // defaults.
    let picked = Value::Object(p.clone());
    let asking = crate::panels::aep_losses::asking(app);
    if !asking
        && (id == "file.import" && crate::panels::dialogs::open_form(app, id, &picked)
            || matches!(id, "file.import" | "file.importMultiple") && crate::panels::forms::open_import_sequence(app, &picked)
            || id == "file.replaceFootage" && crate::panels::forms::open_replace_sequence(app, &picked))
    {
        return Ok(json!({"dialog": id}));
    }
    // An After Effects import that loses something asks first (`panels::aep_losses`).
    match crate::panels::aep_losses::guard(app, id, &picked) {
        Ok(true) => return Ok(json!({"dialog": id})),
        Ok(false) => {}
        Err(e) => {
            app.ui.status = e.clone();
            return Err(e);
        }
    }
    // Save (untitled) becomes Save As.
    let id = if id == "file.save" { "file.saveAs" } else { id };
    let before = home_mark(app);
    let r = app.session.execute(id, Value::Object(p)).map_err(|e| e.to_string());
    if let Err(e) = &r {
        app.ui.status = e.clone();
    }
    if let Ok(result) = &r {
        app.report_import_errors(id, result);
    }
    leave_home_if_opened(app, before, r.is_ok());
    r
}

/// Import After Effects projects dropped or picked together, as File ▸ Import ▸ Adobe After
/// Effects Project… does each: one that would lose parts asks first (the losses prompt), and the
/// ones after it wait in its queue until it is answered (`panels::aep_losses`). Returns the errors
/// of those that could not be imported; each names its file.
pub(crate) fn import_aep_projects(app: &mut EffectcraftApp, paths: Vec<String>) -> Vec<String> {
    let mut errors = Vec::new();
    // An unanswered prompt's projects go first.
    let mut paths = crate::panels::aep_losses::take_unanswered(app).into_iter().chain(paths);
    while let Some(path) = paths.next() {
        if crate::panels::aep_losses::asking(app) {
            let queue = &mut app.dialog_state.aep_losses.queue;
            queue.push(path);
            queue.extend(paths);
            break;
        }
        if let Err(e) = run_with_picked(app, "file.importAep", "path", &json!({}), json!(path)) {
            errors.push(e);
        }
    }
    errors
}

/// File ▸ Import ▸ File… with After Effects projects picked: they import first, as projects
/// ([`import_aep_projects`]), then the other files as footage. Their errors lead the result's
/// `errors` and the status line (callers of the blocking dialog drop the result), or the message
/// when the footage import failed.
fn import_picked_with_aep(app: &mut EffectcraftApp, id: &str, key: &str, params: &Value, aep: Vec<String>, rest: Vec<String>) -> Result<Value, String> {
    let errors = import_aep_projects(app, aep);
    let r = if !rest.is_empty() {
        run_with_picked(app, id, key, params, json!(rest))
    } else if crate::panels::aep_losses::asking(app) {
        Ok(json!({"dialog": "aepLosses"}))
    } else {
        Ok(json!({}))
    };
    if errors.is_empty() {
        return r;
    }
    match r {
        Ok(mut result) => {
            if !result.is_object() {
                result = json!({"result": result});
            }
            let own = result.get("errors").and_then(Value::as_array).cloned().unwrap_or_default();
            let reported = !own.is_empty();
            result["errors"] = Value::Array(errors.into_iter().map(Value::from).chain(own).collect());
            show_result_errors_after_import(app, reported, &result);
            Ok(result)
        }
        Err(e) => {
            let message = format!("{}; {e}", errors.join("; "));
            app.ui.status = message.clone();
            Err(message)
        }
    }
}

/// View ▸ Zoom In / Zoom Out: the next standard magnification (as a share of screen pixels, so
/// 100 % is one comp pixel per screen pixel at any display scaling) above or below `cur`, which is
/// in points per comp pixel like the result (#882).
pub(super) fn zoom_step(cur: f32, ppp: f32, zoom_in: bool) -> f32 {
    const STEPS: [f32; 16] = [0.015, 0.03, 0.0625, 0.125, 0.25, 0.333, 0.5, 0.66, 1.0, 1.5, 2.0, 3.0, 4.0, 8.0, 16.0, 32.0];
    let ppp = if ppp.is_finite() && ppp > 0.0 { ppp } else { 1.0 };
    let shown = cur * ppp;
    let next = if zoom_in {
        STEPS.iter().copied().find(|s| *s > shown + 1e-3).unwrap_or(32.0)
    } else {
        STEPS.iter().rev().copied().find(|s| *s < shown - 1e-3).unwrap_or(0.015)
    };
    next / ppp
}

enum WorkspaceNameOp {
    Delete(String),
    Rename { from: String, to: String },
    None,
}

fn parse_workspace_order(app: &EffectcraftApp, raw_order: &Value) -> Result<Vec<String>, String> {
    let arr = raw_order.as_array().ok_or("`order` must be an array of workspace names")?;
    let mut next = Vec::with_capacity(arr.len());
    for entry in arr {
        let w = entry.as_str().ok_or("`order` entries must be strings")?;
        let valid = crate::dock::WORKSPACES.contains(&w) || app.ui.saved_workspaces.contains_key(w);
        if !valid {
            return Err(format!("no workspace `{w}`"));
        }
        if !next.iter().any(|existing| existing == w) {
            next.push(w.to_string());
        }
    }
    Ok(next)
}

fn parse_workspace_name_op(app: &EffectcraftApp, p: &Value, name: String) -> Result<WorkspaceNameOp, String> {
    let builtin = crate::dock::WORKSPACES.contains(&name.as_str());
    if p.get("delete").and_then(Value::as_bool) == Some(true) {
        if !app.ui.saved_workspaces.contains_key(&name) && !builtin {
            return Err(format!("no workspace `{name}`"));
        }
        return Ok(WorkspaceNameOp::Delete(name));
    }
    if let Some(new) = p.get("rename").and_then(Value::as_str).map(str::trim).filter(|n| !n.is_empty() && *n != name) {
        if builtin {
            return Err(format!("`{name}` is a built-in workspace: save it as a new workspace instead"));
        }
        if !app.ui.saved_workspaces.contains_key(&name) {
            return Err(format!("no workspace `{name}`"));
        }
        return Ok(WorkspaceNameOp::Rename { from: name, to: new.to_string() });
    }
    Ok(WorkspaceNameOp::None)
}

fn edit_workspaces(app: &mut EffectcraftApp, p: &Value) -> Result<Value, String> {
    let reset_order = p.get("resetOrder").and_then(Value::as_bool) == Some(true);
    let order_param = p.get("order");
    let bar_count_param = p.get("barCount");
    let name_param = p.get("name").and_then(Value::as_str).map(str::to_string);
    if !reset_order && order_param.is_none() && bar_count_param.is_none() && name_param.is_none() {
        crate::panels::edit_workspaces::open(app);
        return Ok(Value::Null);
    }

    // Validate the entire request into temporary values before mutating state or persisting.
    let parsed_order = order_param.map(|raw| parse_workspace_order(app, raw)).transpose()?;
    let parsed_bar_count = match bar_count_param {
        Some(raw) => Some(raw.as_u64().ok_or("`barCount` must be a non-negative integer")? as usize),
        None => None,
    };
    let name_op = match name_param {
        Some(name) => parse_workspace_name_op(app, p, name)?,
        None => WorkspaceNameOp::None,
    };

    if reset_order {
        app.ui.workspace_order.clear();
        app.ui.workspace_bar_count = None;
    }
    if let Some(order) = parsed_order {
        app.ui.workspace_order = order;
    }
    if let Some(count) = parsed_bar_count {
        let total = app.workspace_names().len().max(1);
        app.ui.workspace_bar_count = Some(count.clamp(1, total));
    }

    let result = match name_op {
        WorkspaceNameOp::Delete(name) => {
            let removed_idx = app.workspace_names().iter().position(|w| w == &name);
            app.ui.saved_workspaces.remove(&name);
            if let (Some(idx), Some(count)) = (removed_idx, app.ui.workspace_bar_count)
                && idx < count
            {
                app.ui.workspace_bar_count = Some(count.saturating_sub(1).max(1));
            }
            app.ui.workspace_order.retain(|w| w != &name);
            if app.ui.workspace == name {
                app.set_workspace("Default");
            }
            json!({"deleted": name})
        }
        WorkspaceNameOp::Rename { from, to } => {
            // Preserve implicit alphabetical position if `from` isn't already in `workspace_order`.
            let mut order = if app.ui.workspace_order.iter().any(|w| w == &from) { app.ui.workspace_order.clone() } else { app.workspace_names() };
            if let Some(dock) = app.ui.saved_workspaces.remove(&from) {
                app.ui.saved_workspaces.insert(to.clone(), dock);
            }
            for entry in &mut order {
                if *entry == from {
                    *entry = to.clone();
                }
            }
            app.ui.workspace_order = order;
            if app.ui.workspace == from {
                app.ui.workspace = to.clone();
            }
            json!({"renamed": to})
        }
        WorkspaceNameOp::None => json!({"workspaces": app.workspace_names(), "barCount": app.workspace_bar_count()}),
    };

    app.store_saved_workspaces()?;
    Ok(result)
}
