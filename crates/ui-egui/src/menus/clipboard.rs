use super::{EffectcraftApp, PanelKind, Value, json, run_engine};
use crate::ClipboardSvgOffer;
use effectcraft_engine::{CompSelection, project::ItemId, time::Tick};
use std::sync::mpsc::{Receiver, TryRecvError};

#[derive(Clone)]
pub(super) enum PasteOffer {
    Text(String),
    Image(std::sync::Arc<egui::ColorImage>),
}

pub(super) fn offer_id() -> egui::Id {
    egui::Id::unique("system-paste")
}

/// Whether the paste being run brought a picture.
pub(super) fn image_offered(ctx: &egui::Context) -> bool {
    matches!(ctx.data(|data| data.get_temp::<Option<PasteOffer>>(offer_id())).flatten(), Some(PasteOffer::Image(_)))
}

pub(crate) struct PendingSvgPaste {
    answer: Receiver<ClipboardSvgOffer>,
    offer: Option<PasteOffer>,
    epoch: u64,
    revision: u64,
    comp: Option<ItemId>,
    requested_time: Tick,
    time: Tick,
    selection: CompSelection,
    copies: u64,
    /// A picture pasted with the Project panel focused; that panel takes nothing else.
    into_project: bool,
}

pub(super) const PASTE_PENDING: &str = "A clipboard paste is already in progress";

impl PendingSvgPaste {
    fn matches_session(&self, app: &EffectcraftApp) -> bool {
        let state = &app.session.state;
        self.epoch == app.session.script_ui.project_epoch
            && self.revision == app.session.revision
            && self.comp == app.session.active_comp_id()
            && self.time == app.session.time()
            && self.selection.layers == state.selected_layers
            && self.selection.props == state.selected_props
            && self.selection.keys == state.selected_keys
            && self.selection.vertices == state.selected_vertices
            && self.copies == app.session.copies
            && state.text_edit.is_none()
            && (app.ui.focused == PanelKind::Project) == self.into_project
            && app.dialog.is_none()
            && !crate::panels::scriptui_view::modal_window_open(app)
            && crate::control::check_script_render(app, "edit.paste").is_ok()
    }

    pub(super) fn matches_context(&self, app: &EffectcraftApp, ctx: &egui::Context) -> bool {
        self.matches_session(app) && crate::native_menu::text_field_window(ctx).is_none()
    }

    pub(crate) fn advance_preview_time(&mut self, before: Tick, after: Tick) {
        if self.time == before {
            self.time = after;
        }
    }
}

pub(crate) fn pending_for_history(app: &EffectcraftApp) -> bool {
    app.pending_svg_paste.as_ref().is_some_and(|paste| paste.matches_session(app))
}

pub(super) fn paste(app: &mut EffectcraftApp, ctx: &egui::Context) -> Result<Value, String> {
    let offer = ctx.data_mut(|data| data.remove_temp::<Option<PasteOffer>>(offer_id())).flatten();
    if app.session.command_gate.is_none() && app.hooks.clipboard_svg.is_some() {
        if app.pending_svg_paste.as_ref().is_some_and(|paste| paste.matches_context(app, ctx)) {
            return Err(crate::i18n::tr(PASTE_PENDING).into());
        }
        app.pending_svg_paste = None;
    }
    if app.clipboard_copy_frame == Some(ctx.cumulative_frame_nr()) {
        return run_engine(app, ctx, "edit.paste", json!({}));
    }
    if app.session.command_gate.is_some() || app.hooks.clipboard_svg.is_none() {
        return paste_sources(app, ctx, ClipboardSvgOffer::default(), offer, None);
    }
    if !app.hooks.clipboard_svg_offered
        && app.session.is_enabled("edit.paste")
        && matches!(&offer, Some(PasteOffer::Text(text)) if *text == super::frontend::clipboard_text(&app.session))
    {
        return run_engine(app, ctx, "edit.paste", json!({}));
    }
    let event_text = match &offer {
        Some(PasteOffer::Text(text)) if !text.is_empty() => Some(text.clone()),
        _ => None,
    };
    let bitmap = match &offer {
        Some(PasteOffer::Image(image)) => Some(image.clone()),
        _ => None,
    };
    if let Some(answer) = app.hooks.clipboard_svg.as_mut().and_then(|read| read(event_text, bitmap)) {
        let state = &app.session.state;
        let time = app.session.time();
        app.pending_svg_paste = Some(PendingSvgPaste {
            answer,
            into_project: app.ui.focused == PanelKind::Project && matches!(offer, Some(PasteOffer::Image(_))),
            offer,
            epoch: app.session.script_ui.project_epoch,
            revision: app.session.revision,
            comp: app.session.active_comp_id(),
            requested_time: time,
            time,
            selection: CompSelection {
                layers: state.selected_layers.clone(),
                props: state.selected_props.clone(),
                keys: state.selected_keys.clone(),
                vertices: state.selected_vertices.clone(),
            },
            copies: app.session.copies,
        });
        return Ok(Value::Null);
    }
    Err(crate::i18n::tr(PASTE_PENDING).into())
}

pub(crate) fn poll(app: &mut EffectcraftApp, ctx: &egui::Context) {
    let Some(pending) = app.pending_svg_paste.take() else { return };
    if !pending.matches_context(app, ctx) {
        app.ui.status = crate::i18n::tr("Clipboard paste canceled because the editing context changed").into();
        ctx.request_repaint();
        return;
    }
    let native = match pending.answer.try_recv() {
        Ok(native) => native,
        Err(TryRecvError::Empty) => {
            app.pending_svg_paste = Some(pending);
            return;
        }
        Err(TryRecvError::Disconnected) => ClipboardSvgOffer::default(),
    };
    ctx.request_repaint();
    if let Err(error) = paste_sources(app, ctx, native, pending.offer, Some(pending.requested_time)) {
        app.ui.status = error;
    }
}

/// Write `data` as `pasted_001.<extension>` in `folder`, or under the next free number. The name is
/// taken and the file created in one step, so another window pasting there can't replace it.
fn store_pasted(folder: &std::path::Path, extension: &str, data: &[u8]) -> std::io::Result<String> {
    use std::io::Write as _;
    std::fs::create_dir_all(folder)?;
    let mut n = 1u32;
    loop {
        let path = folder.join(format!("pasted_{n:03}.{extension}"));
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut file) => {
                return match file.write_all(data) {
                    Ok(()) => Ok(path.to_string_lossy().into_owned()),
                    Err(error) => {
                        drop(file);
                        let _ = std::fs::remove_file(&path);
                        Err(error)
                    }
                };
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => n += 1,
            Err(error) => return Err(error),
        }
    }
}

/// Paste a copied picture (#5646), or the SVG `markup` offered with it: save it as
/// `Pasted/pasted_001.png` (`.svg`) beside the project, so the
/// project still finds it later, then import that file as a layer at the time of the paste. With
/// no composition open it becomes a new one; with the Project panel focused it only imports. An
/// unsaved project has no folder yet: its Save dialog opens first.
fn paste_image(
    app: &mut EffectcraftApp,
    ctx: &egui::Context,
    image: &egui::ColorImage,
    markup: Option<&str>,
    requested_time: Option<Tick>,
) -> Result<Value, String> {
    use crate::i18n::{tr, tr_args};
    if app.session.path.is_none() {
        super::invoke(app, ctx, "file.save", json!({}))?;
    }
    // Cancelled, or a dialog that answers in a later frame.
    let Some(folder) = app.session.path.as_deref().and_then(|p| std::path::Path::new(p).parent()).map(|p| p.join("Pasted")) else {
        return Err(tr("Save the project, then paste the image again: it is saved in a folder next to the project").into());
    };
    let failed = |error: String| tr_args("The pasted image could not be saved: {}", &[&error]);
    let stored = match markup {
        Some(svg) => store_pasted(&folder, "svg", svg.as_bytes()),
        None => {
            let [width, height] = image.size;
            let rgba: Vec<u8> = image.pixels.iter().flat_map(|p| p.to_srgba_unmultiplied()).collect();
            let png = crate::control::compressed_png(&rgba, width as u32, height as u32).map_err(failed)?;
            store_pasted(&folder, "png", &png)
        }
    };
    let path = stored.map_err(|e| failed(format!("{}: {e}", folder.display())))?;
    let time = requested_time.unwrap_or_else(|| app.session.time());
    let new_comp = app.session.active_comp_id().is_none();
    let add_to_comp = !new_comp && app.ui.focused != PanelKind::Project;
    let pasted = run_engine(app, ctx, "file.import", json!({"paths": [path], "newComp": new_comp, "addToComp": add_to_comp, "time": time.seconds()}))?;
    match pasted["errors"].as_array().and_then(|errors| errors.first()).and_then(Value::as_str) {
        Some(error) => Err(error.into()),
        None => Ok(pasted),
    }
}

fn paste_sources(
    app: &mut EffectcraftApp,
    ctx: &egui::Context,
    native: ClipboardSvgOffer,
    offer: Option<PasteOffer>,
    requested_time: Option<Tick>,
) -> Result<Value, String> {
    let (offered_text, bitmap) = match offer {
        Some(PasteOffer::Text(text)) => (Some(text), None),
        Some(PasteOffer::Image(image)) => (None, Some(image)),
        None => (None, None),
    };
    // A shape layer needs a composition to go into. The Project panel, and a project with no
    // composition open, take the SVG as a file, as they take the bitmap.
    let as_file = bitmap.is_some() && (app.ui.focused == PanelKind::Project || app.session.active_comp_id().is_none());
    let markup = native.svg.as_ref().or(native.text.as_ref().filter(|text| effectcraft_engine::vector::is_svg_text(text))).filter(|_| as_file).cloned();
    let (native_svg, native_text) = if as_file { (None, None) } else { (native.svg, native.text) };
    let mut last_error = native.error;
    let mut try_svg = |app: &mut EffectcraftApp, text: Option<String>, advertised_svg: bool| {
        let svg = text.filter(|text| advertised_svg || effectcraft_engine::vector::is_svg_text(text))?;
        let previous_status = app.ui.status.clone();
        match run_engine(app, ctx, "edit.pasteSvg", json!({"svg": svg})) {
            Ok(result) => Some(result),
            Err(error) => {
                last_error.get_or_insert(error);
                app.ui.status = previous_status;
                None
            }
        }
    };
    let pasted = try_svg(app, native_svg, true).or_else(|| try_svg(app, offered_text, false)).or_else(|| try_svg(app, native_text, false));
    if let Some(result) = pasted {
        return Ok(result);
    }
    if native.changed {
        return Err(crate::i18n::tr("Clipboard paste canceled because the system clipboard changed").into());
    }
    if let Some(image) = bitmap {
        // An agent's request never saves the user's clipboard.
        return match last_error {
            Some(error) => Err(error),
            None if app.session.command_gate.is_some() => Ok(Value::Null),
            None => paste_image(app, ctx, &image, markup.as_deref(), requested_time)
                .inspect_err(|error| app.push_error_toast(crate::ErrorToast::new([error.as_str()], None))),
        };
    }
    let preview_time = app.session.time();
    let restore_preview = requested_time.filter(|time| *time != preview_time);
    if let Some(time) = restore_preview {
        app.session.set_time(time);
    }
    let result = run_engine(app, ctx, "edit.paste", json!({}));
    if restore_preview.is_some() {
        app.session.set_time(preview_time);
    }
    match result {
        Ok(result) => {
            if last_error.is_some() {
                app.ui.status = crate::i18n::tr("SVG paste failed. EffectCraft used its internal clipboard.").into();
            }
            Ok(result)
        }
        Err(error) => Err(last_error.unwrap_or(error)),
    }
}
