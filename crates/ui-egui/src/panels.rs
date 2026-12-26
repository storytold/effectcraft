//! Panel bodies.

pub mod aep_losses;
pub mod anim_tools;
pub mod camera_tracker_ui;
pub mod comp_settings;
pub mod content_fill_panel;
pub mod crypto_pick;
pub mod delete_items;
pub mod dialogs;
pub mod dialogs_3d;
pub(crate) mod drag_preview;
pub mod effect_controls;
pub mod effects_presets;
pub mod essential;
pub mod expr_bar;
pub mod expr_editor;
pub mod flowchart;
pub mod footage_panel;
pub mod forms;
pub mod fx_editors;
pub mod fx_widgets;
pub mod gradient_editor;
pub mod gradient_handles;
pub mod graph;
pub mod graph_tools;
pub mod home;
pub mod import_dialog;
pub mod info;
pub mod key_dialogs;
pub mod layer_panel;
pub mod layer_styles_dialog;
pub mod learn;
pub mod live_preview;
pub mod markers_ui;
pub mod media_panels;
pub mod misc;
pub mod object_matte_tool;
pub mod paint_panels;
pub mod panel_kit;
pub mod path_vr_panels;
pub mod precomp;
pub(crate) mod preview_merge;
pub mod primitive_dialog;
pub mod project;
pub mod properties;
pub mod puppet_tool;
pub mod purge_confirm;
pub mod render_queue;
pub mod roto_tool;
pub mod rq_templates;
pub mod scopes_panel;
pub mod script_console;
pub mod scriptui_view;
pub mod settings;
pub mod shortcut_editor;
pub mod templates;
pub mod text_panels;
pub mod text_range_handles;
pub mod timeline;
pub mod tracker;
pub mod unprecompose;
pub mod unsaved;
pub mod viewer;
pub mod viewer_drop;
pub mod viewer_overlays;
pub mod viewer_text;
pub mod viewer_tools;
pub mod viewers;
pub mod waveform;

use crate::i18n::tr;
use effectcraft_engine::Session;
use effectcraft_engine::project::Comp;
use effectcraft_engine::time::Tick;
use egui::Rect;

use crate::EffectcraftApp;
use crate::dock::PanelKind;

/// Drag-and-drop payloads between panels.
#[derive(Clone, Debug)]
pub enum DragPayload {
    /// A project item (footage, comp, solid).
    Item(u64),
    /// An effect id from Effects & Presets.
    Effect(String),
    /// An animation preset from Effects & Presets, with its display name for the drag ghost.
    Preset { preset: PresetRef, name: String },
    /// A property dragged from the timeline (to the Essential Graphics panel).
    Property { layer: u64, prop: u64 },
    /// Files from the Media Browser (import; into the timeline: import and add).
    Files(Vec<String>),
}

/// An animation preset in Effects & Presets.
#[derive(Clone, Debug, PartialEq)]
pub enum PresetRef {
    /// A text animation preset id (`layer.applyTextPreset`).
    Text(String),
    /// A built-in animation preset id, e.g. a transition (`anim.applyBuiltinPreset`).
    Builtin(String),
    /// A user `.ecpreset` file path (`anim.applyPreset`).
    File(String),
}

impl PresetRef {
    /// The command and params that apply the preset to the selected layers.
    pub fn command(&self) -> (&'static str, serde_json::Value) {
        match self {
            PresetRef::Text(id) => ("layer.applyTextPreset", serde_json::json!({"preset": id})),
            PresetRef::Builtin(id) => ("anim.applyBuiltinPreset", serde_json::json!({"preset": id})),
            PresetRef::File(path) => ("anim.applyPreset", serde_json::json!({"path": path})),
        }
    }

    /// The command and params that apply the preset to `layer` (a drop target).
    pub fn apply_to(&self, layer: u64) -> (&'static str, serde_json::Value) {
        let (id, mut params) = self.command();
        if let Some(obj) = params.as_object_mut() {
            // `layer.applyTextPreset` takes one `layer`; the animation preset commands take `layers`.
            match self {
                PresetRef::Text(_) => obj.insert("layer".into(), serde_json::json!(layer)),
                PresetRef::Builtin(_) | PresetRef::File(_) => obj.insert("layers".into(), serde_json::json!([layer])),
            };
        }
        (id, params)
    }
}

/// Layers carried by a Project item drag. Dragging a selected item uses the
/// complete selection, while dragging an unselected item uses only that item.
/// Folders and data files are not composition layers, and the composition the
/// drop lands in is left out of a selection: it cannot contain itself, and one
/// such item would make the engine refuse the whole drop (#2589).
pub(crate) fn project_drop_items(app: &EffectcraftApp, dragged: u64, target: Option<effectcraft_engine::project::ItemId>) -> Vec<u64> {
    use effectcraft_engine::project::{FootageKind, ItemId, ItemKind};

    let selected = &app.session.state.project_selection;
    let candidates: Vec<u64> = if selected.iter().any(|id| id.0 == dragged) {
        selected.iter().map(|id| id.0).collect()
    } else {
        // One unselected item goes through as is, so a folder or data file still gets the
        // engine's error instead of a silent no-op. The composition the drop lands in is the
        // one case that never reaches it, selected or not (#2589).
        return if Some(ItemId(dragged)) == target { Vec::new() } else { vec![dragged] };
    };
    candidates
        .into_iter()
        .filter(|id| {
            if Some(ItemId(*id)) == target {
                return false;
            }
            app.session.project.item(ItemId(*id)).is_some_and(|item| match &item.kind {
                ItemKind::Comp(_) | ItemKind::Solid(_) => true,
                ItemKind::Footage(f) => f.kind != FootageKind::Data,
                ItemKind::Folder => false,
            })
        })
        .collect()
}

/// The current time formatted per project settings (timecode with `;` for drop-frame, frames
/// or Feet + Frames).
pub fn timecode(session: &Session, comp: &Comp, t: Tick) -> String {
    effectcraft_engine::commands::time::display_time(session, comp, t)
}

/// A length (a Duration) formatted per project settings, with no start offset.
pub fn duration(session: &Session, comp: &Comp, len: Tick) -> String {
    effectcraft_engine::commands::time::display_duration(session, comp, len)
}

/// Ctrl/Cmd-click on a current-time display toggles the project's Time Display Style between
/// Timecode and Frames, as in After Effects (through Project Settings: one undo step).
pub(crate) fn toggle_time_display(app: &mut EffectcraftApp, resp: &egui::Response) {
    if !(resp.clicked() && resp.ctx.input(|i| i.modifiers.command)) {
        return;
    }
    let timecode = app.session.project.settings.time_display == effectcraft_engine::project::TimeDisplayStyle::Timecode;
    if let Err(e) = app.session.execute("file.projectSettings", serde_json::json!({"timeDisplay": if timecode { "frames" } else { "timecode" }})) {
        app.ui.status = e.to_string();
    }
}

/// Spacebar held outside a text field: the Hand tool (drags pan the viewer and scroll the
/// Timeline).
pub(crate) fn space_hand(ctx: &egui::Context) -> bool {
    ctx.input(|i| i.key_down(egui::Key::Space)) && !crate::framework::widget_has_keyboard(ctx)
}

/// What a scroll gesture over a viewer (Composition, Layer) does this frame.
pub(crate) struct ViewerScroll {
    /// Points to pan by: a two-finger trackpad scroll.
    pub pan: egui::Vec2,
    /// Factor to zoom by around the pointer: a pinch, Ctrl/Cmd+scroll, a mouse wheel, or
    /// Alt + a trackpad scroll.
    pub zoom: f32,
    /// The gesture came from a trackpad (or is still the smoothed tail of one).
    pub trackpad: bool,
    /// Unmodified mouse-wheel lines this frame. Zero for a trackpad, a point-unit wheel, or
    /// Ctrl/Cmd/Alt+wheel.
    pub wheel_lines: f32,
    /// This frame has a Ctrl/Cmd/Alt mouse-wheel event, which keeps zooming.
    pub wheel_modified: bool,
    /// The pan is the smoothed tail of a trackpad swipe after the fingers lifted (momentum).
    pub momentum: bool,
    /// Shift is held, or was with the gesture's last wheel event.
    pub shift: bool,
    /// This frame has a pinch of its own (a zoom gesture or two fingers on a touch screen): part
    /// of `zoom` that is never a swipe's momentum.
    pub pinch: bool,
    /// What the wheel events moved this frame, both ways: `pan` is egui's, which it turns sideways
    /// while Shift is held. Events with Alt, Cmd or Ctrl are left out.
    pub raw: egui::Vec2,
    /// Shift was held at any time during the gesture under way (one that began with
    /// [`egui::TouchPhase::Start`]), or with the last wheel event.
    pub held_shift: bool,
    /// Alt was held at any time during the gesture under way.
    pub held_alt: bool,
}

/// The modifiers of the scroll gesture under way, kept as egui keeps them: taken as it starts,
/// added when pressed during it.
#[derive(Clone, Copy, Default, PartialEq)]
struct ScrollLatch {
    shift: bool,
    alt: bool,
    gesture: bool,
}

impl ScrollLatch {
    fn after(self, phase: egui::TouchPhase, mods: egui::Modifiers) -> Self {
        match phase {
            egui::TouchPhase::Start => Self { shift: mods.shift, alt: mods.alt, gesture: true },
            egui::TouchPhase::Move if self.gesture => Self { shift: self.shift || mods.shift, alt: self.alt || mods.alt, gesture: true },
            egui::TouchPhase::End | egui::TouchPhase::Cancel => Self { gesture: false, ..self },
            _ => Self { shift: mods.shift, alt: false, gesture: false },
        }
    }
}

/// Splits the frame's scroll input into a viewer pan and a zoom: a mouse wheel zooms and a
/// trackpad's two-finger scroll pans.
///
/// Where the platform names the device (`MouseWheelSource`, macOS), that decides. Elsewhere a
/// wheel scrolls in lines, but in a browser and with some high-resolution wheels it scrolls in
/// points like a trackpad does, so the unit alone doesn't tell them apart. A scroll in points is
/// a trackpad's once it has shown what a wheel can't do: a touch phase, movement on both axes at
/// once, or a pinch. That holds until a wheel scrolls in lines. Until then the vertical part
/// zooms; the horizontal part always pans.
pub(crate) fn viewer_scroll(ctx: &egui::Context) -> ViewerScroll {
    let id = egui::Id::unique("viewer-scroll-trackpad");
    // The scroll is smoothed over the frames after its event, so the device is remembered.
    let was: bool = ctx.data(|d| d.get_temp(id)).unwrap_or(false);
    let trackpad = ctx.input(|i| {
        i.events.iter().fold(was, |t, e| match e {
            egui::Event::MouseWheel { source: egui::MouseWheelSource::Trackpad | egui::MouseWheelSource::Momentum, .. } => true,
            egui::Event::MouseWheel { source: egui::MouseWheelSource::Wheel, .. } => false,
            egui::Event::MouseWheel { unit: egui::MouseWheelUnit::Point, delta, phase, modifiers, .. } => {
                // Shift turns a wheel's scroll sideways, which is still one axis.
                t || *phase == egui::TouchPhase::Start || (delta.x != 0.0 && delta.y != 0.0 && !modifiers.shift)
            }
            egui::Event::MouseWheel { .. } => false,
            egui::Event::Zoom(_) => true,
            _ => t,
        })
    });
    if trackpad != was {
        ctx.data_mut(|d| d.insert_temp(id, trackpad));
    }
    let (scroll, pinch, alt) = ctx.input(|i| (i.smooth_scroll_delta, i.zoom_delta(), i.modifiers.alt));
    let pinch = if pinch.is_finite() && pinch > 0.0 { pinch } else { 1.0 };
    let scroll = if scroll.x.is_finite() && scroll.y.is_finite() { scroll } else { egui::Vec2::ZERO };
    let (wheel_lines, wheel_modified) = ctx.input(|i| {
        let mut lines = 0.0;
        let mut modified = false;
        if !trackpad {
            for event in &i.events {
                if let egui::Event::MouseWheel { unit: egui::MouseWheelUnit::Line, delta, modifiers, source, .. } = event
                    && !matches!(source, egui::MouseWheelSource::Trackpad | egui::MouseWheelSource::Momentum)
                {
                    if modifiers.command || modifiers.ctrl || modifiers.alt {
                        modified = true;
                    } else {
                        lines += delta.y;
                    }
                }
            }
        }
        (lines, modified)
    });
    let (pan, zoom) = if trackpad && !alt {
        (scroll, pinch)
    } else if alt {
        (egui::Vec2::ZERO, pinch * (scroll.y / 300.0).exp())
    } else {
        (egui::vec2(scroll.x, 0.0), pinch * (scroll.y / 300.0).exp())
    };
    // Momentum and Shift belong to the gesture's last wheel event, so they hold for its smoothed tail.
    let latch = egui::Id::unique("viewer-scroll-latch");
    let latched: (bool, bool) = ctx.data(|d| d.get_temp(latch)).unwrap_or_default();
    let (momentum, shift) = ctx.input(|i| {
        i.events.iter().fold(latched, |(m, s), e| match e {
            egui::Event::MouseWheel { source, modifiers, .. } => (matches!(source, egui::MouseWheelSource::Momentum), modifiers.shift),
            _ => (m, s),
        })
    });
    if (momentum, shift) != latched {
        ctx.data_mut(|d| d.insert_temp(latch, (momentum, shift)));
    }
    let shift = shift || ctx.input(|i| i.modifiers.shift);
    let pinch = ctx.input(|i| i.multi_touch().is_some() || i.events.iter().any(|e| matches!(e, egui::Event::Zoom(_))));
    let held_id = egui::Id::unique("viewer-scroll-held");
    let before: ScrollLatch = ctx.data(|d| d.get_temp(held_id)).unwrap_or_default();
    let held = ctx.input(|i| {
        i.events.iter().fold(before, |held, e| match e {
            egui::Event::MouseWheel { phase, modifiers, .. } => held.after(*phase, *modifiers),
            _ => held,
        })
    });
    if held != before {
        ctx.data_mut(|d| d.insert_temp(held_id, held));
    }
    let line = ctx.options(|o| o.input_options.line_scroll_speed);
    let raw = ctx.input(|i| {
        i.events.iter().fold(egui::Vec2::ZERO, |sum, e| match e {
            egui::Event::MouseWheel { unit, delta, modifiers, phase: egui::TouchPhase::Move, .. }
                if !(modifiers.alt || modifiers.ctrl || modifiers.command) && delta.x.is_finite() && delta.y.is_finite() =>
            {
                sum + if *unit == egui::MouseWheelUnit::Point { *delta } else { *delta * line }
            }
            _ => sum,
        })
    });
    ViewerScroll { pan, zoom, trackpad, wheel_lines, wheel_modified, momentum, shift, pinch, raw, held_shift: held.shift, held_alt: held.alt }
}

/// A panel of options laid out top-down from `rect.min`, which returns where they end: they
/// scroll while they are taller than the dock gives the panel, so a large neighbour cannot push
/// them out of reach (#271). The rect it gets starts `offset` above the content and ends at its
/// bottom, so painters clipped to it still clip at the panel's edges.
fn scrolled(app: &mut EffectcraftApp, ui: &mut egui::Ui, p: PanelKind, rect: Rect, body: fn(&mut EffectcraftApp, &mut egui::Ui, Rect) -> f32) {
    let scroll = crate::widgets::PanelScroll::begin(ui, egui::Id::unique(("panel-scroll", p.id())), rect);
    let mut rows = scroll.content;
    rows.min.y -= scroll.offset;
    let bottom = body(app, ui, rows);
    let t = app.tokens;
    // (Automation ids are lowerCamel: `tracker.scroll`.)
    let id = p.id();
    let key = format!("{}{}.scroll", id[..1].to_ascii_lowercase(), &id[1..]);
    scroll.end(ui, &mut app.auto, &key, bottom + 10.0 - rows.min.y, &t);
}

pub fn show(app: &mut EffectcraftApp, ui: &mut egui::Ui, p: PanelKind, rect: Rect) {
    match p {
        PanelKind::Composition => viewers::show(app, ui, 0, rect),
        PanelKind::Viewer(n) => viewers::show(app, ui, n, rect),
        PanelKind::Timeline => timeline::show(app, ui, rect),
        PanelKind::Project => project::show(app, ui, rect),
        PanelKind::EffectControls => effect_controls::show(app, ui, rect),
        PanelKind::EffectsPresets => effects_presets::show(app, ui, rect),
        PanelKind::Info => info::show(app, ui, rect),
        PanelKind::Preview => misc::preview(app, ui, rect),
        PanelKind::Character => text_panels::character(app, ui, rect),
        PanelKind::Paragraph => text_panels::paragraph(app, ui, rect),
        PanelKind::Align => scrolled(app, ui, p, rect, text_panels::align),
        PanelKind::Properties => properties::show(app, ui, rect),
        PanelKind::Audio => misc::audio(app, ui, rect),
        PanelKind::History => misc::history(app, ui, rect),
        PanelKind::Markers => misc::markers(app, ui, rect),
        PanelKind::MaskInterpolation => scrolled(app, ui, p, rect, anim_tools::mask_interpolation),
        PanelKind::ScriptConsole => script_console::show(app, ui, rect),
        PanelKind::Wiggler => scrolled(app, ui, p, rect, anim_tools::wiggler),
        PanelKind::Smoother => scrolled(app, ui, p, rect, anim_tools::smoother),
        PanelKind::MotionSketch => scrolled(app, ui, p, rect, anim_tools::motion_sketch),
        PanelKind::RenderQueue => render_queue::show(app, ui, rect),
        PanelKind::Tracker => scrolled(app, ui, p, rect, tracker::show),
        PanelKind::Layer => layer_panel::show(app, ui, rect),
        PanelKind::Paint => scrolled(app, ui, p, rect, paint_panels::paint),
        PanelKind::Brushes => scrolled(app, ui, p, rect, paint_panels::brushes),
        PanelKind::EssentialGraphics => essential::show(app, ui, rect),
        PanelKind::ScriptPanel(id) => scriptui_view::panel(app, ui, rect, id),
        PanelKind::Flowchart => flowchart::show(app, ui, rect),
        PanelKind::LumetriScopes => scopes_panel::show(app, ui, rect),
        PanelKind::Footage => footage_panel::show(app, ui, rect),
        PanelKind::MediaBrowser => media_panels::media_browser(app, ui, rect),
        PanelKind::Metadata => scrolled(app, ui, p, rect, media_panels::metadata),
        PanelKind::Progress => media_panels::progress(app, ui, rect),
        PanelKind::ContentAwareFill => scrolled(app, ui, p, rect, content_fill_panel::show),
        PanelKind::CreateNullsFromPaths => scrolled(app, ui, p, rect, path_vr_panels::create_nulls),
        PanelKind::VrCompEditor => scrolled(app, ui, p, rect, path_vr_panels::vr_editor),
    }
}

/// The open ≡ panel menu: the panel, where it opens and the viewport that owns the click.
pub(crate) type OpenPanelMenu = (PanelKind, egui::Pos2, egui::ViewportId);

/// The main window's pass of the ≡ panel menu (opened from a tab).
pub fn panel_menu_popup(app: &mut EffectcraftApp, ui: &mut egui::Ui) {
    panel_menu_area(app, ui);
}

/// The ≡ panel menu, drawn in the viewport that owns the click that opened it: a panel in its own
/// OS window opens its menu in that window, at that window's coordinates, instead of in the main
/// window.
pub(crate) fn panel_menu_area(app: &mut EffectcraftApp, ui: &mut egui::Ui) {
    let id = egui::Id::unique("panel-menu");
    let viewport = ui.ctx().viewport_id();
    let Some((panel, pos, owner)) = ui.ctx().data(|d| d.get_temp::<OpenPanelMenu>(id)) else { return };
    if owner != viewport {
        // a press in another window dismisses the menu, as a press elsewhere in its own does
        if ui.ctx().input(|i| i.pointer.any_pressed()) {
            ui.ctx().data_mut(|d| d.remove::<OpenPanelMenu>(id));
        }
        return;
    }
    let mut close = false;
    let area_id = id.with("area");
    // a small window (a floated panel can be narrower than the menu) gets the menu at its width
    let width = (ui.ctx().content_rect().width() - 16.0).max(0.0);
    let grew = ui.ctx().data_mut(|d| {
        let last = d.get_temp::<f32>(area_id);
        d.insert_temp(area_id, width);
        last.is_some_and(|last| width > last)
    });
    // measured afresh on each opening, as egui's popups are: its items and its window change between
    // openings. A window that grows under it gives back the width a narrower one took.
    let opening = ui.ctx().read_response(area_id).is_none() || grew;
    let area = egui::Area::new(area_id).order(egui::Order::Foreground).fixed_pos(pos).sizing_pass(opening).show(ui.ctx(), |ui| {
        egui::Frame::popup(ui.style()).show(ui, |ui| {
            ui.set_min_width(200.0_f32.min(width));
            // only ever narrows what the area measured: the separator fills whatever width it is given
            ui.set_max_width(ui.max_rect().width().min(width));
            // Justified: each entry spans the menu, so a press anywhere along it takes the entry.
            ui.with_layout(egui::Layout::top_down_justified(egui::Align::LEFT), |ui| {
                if ui.button(tr("Close Panel")).clicked() {
                    let _ = app.dock_command(ui.ctx(), craft_behavior::dock::Action::close(panel));
                    close = true;
                }
                let floating = crate::dock::WorkspaceExt::is_floating(&app.ui.dock, panel);
                if !floating && ui.button(tr("Undock Panel")).clicked() {
                    let r = crate::dock_ui::default_float_rect(ui.ctx().content_rect());
                    let _ = app.dock_command(ui.ctx(), craft_behavior::dock::Action::float(panel, r));
                    close = true;
                }
                // Multiple monitors: an OS window of its own, which can go on another screen. Where
                // egui embeds viewports (the web), floating windows stay in the page.
                if !ui.ctx().embed_viewports() {
                    let windowed = app.in_panel_window(panel);
                    if ui.button(if windowed { tr("Move Panel to Main Window") } else { tr("Move Panel to New Window") }).clicked() {
                        let _ = crate::menus::invoke(app, &ui.ctx().clone(), "window.panelWindow", serde_json::json!({"panel": panel, "window": !windowed}));
                        close = true;
                    }
                }
                if !floating && ui.button(if app.ui.maximized == Some(panel) { tr("Restore Panel Size") } else { tr("Maximize Panel") }).clicked() {
                    app.toggle_maximize(panel);
                    close = true;
                }
                ui.separator();
                match panel {
                    PanelKind::Timeline => {
                        for (label, id) in [
                            ("Hide Shy Layers", "hideShy"),
                            ("Enable Frame Blending", "frameBlending"),
                            ("Enable Motion Blur", "motionBlur"),
                            ("Draft 3D", "draft3d"),
                        ] {
                            if ui.button(label).clicked() {
                                let _ = app.session.execute("comp.setSwitch", serde_json::json!({"switch": id}));
                                close = true;
                            }
                        }
                        if ui.button(tr("Composition Settings…")).clicked() {
                            let _ = dialogs::open_comp_settings(app);
                            close = true;
                        }
                    }
                    PanelKind::Composition | PanelKind::Viewer(_) => {
                        let scope = format!("panel.menu.{}", panel.id());
                        let comp = viewers::id_of(panel).and_then(|id| viewers::comp_of(app, id));
                        let mut picked = None;
                        if let Some(comp) = comp {
                            picked = viewer::comp_entries(ui, &mut app.auto, &app.session, &scope, comp);
                            ui.separator();
                        }
                        let params = serde_json::json!({});
                        // New Viewer and View Options… follow their registered commands' availability;
                        // Show Grid and Title/Action Safe stay enabled as before.
                        for (key, command, label, registered) in [
                            ("newViewer", "view.newViewer", "New Viewer", true),
                            ("viewOptions", "view.options", "View Options…", true),
                            ("grid", "view.grid", "Show Grid", false),
                            ("safeMargins", "view.safeMargins", "Title/Action Safe", false),
                        ] {
                            let enabled = !registered || app.session.is_enabled(command);
                            let response = ui.add_enabled(enabled, egui::Button::new(crate::i18n::context_item(command, &params, label)));
                            app.auto.add(&format!("{scope}.{key}"), response.rect, label);
                            if response.clicked() {
                                picked = Some((command.to_owned(), params.clone()));
                            }
                        }
                        if let Some((command, params)) = picked {
                            if let Err(e) = crate::menus::invoke(app, &ui.ctx().clone(), &command, params) {
                                app.ui.status = e;
                            }
                            close = true;
                        }
                    }
                    _ => {
                        ui.label(egui::RichText::new(crate::i18n::label(app, "window.panel", panel.title())).weak());
                    }
                }
            });
        });
    });
    if close || crate::widgets::pressed_outside(ui.ctx(), &area.response) {
        ui.ctx().data_mut(|d| d.remove::<OpenPanelMenu>(id));
    }
}

#[cfg(test)]
mod panel_menu_viewport_tests {
    use super::*;
    use effectcraft_engine::Session;

    fn menu_id() -> egui::Id {
        egui::Id::unique("panel-menu")
    }

    fn open(ctx: &egui::Context, owner: egui::ViewportId) {
        ctx.data_mut(|d| d.insert_temp::<OpenPanelMenu>(menu_id(), (PanelKind::Timeline, egui::pos2(20.0, 20.0), owner)));
    }

    fn is_open(ctx: &egui::Context) -> bool {
        ctx.data(|d| d.get_temp::<OpenPanelMenu>(menu_id())).is_some()
    }

    /// One pass of `viewport` (a window `width` wide) that draws the menu as the app does: the
    /// main window through `panel_menu_popup`, a panel's own window through `panel_menu_area`.
    /// Returns where the menu was drawn in that pass.
    fn pass(app: &mut EffectcraftApp, ctx: &egui::Context, viewport: egui::ViewportId, width: f32, events: Vec<egui::Event>) -> Option<egui::Rect> {
        let mut viewports = egui::ViewportIdMap::default();
        viewports.insert(viewport, egui::ViewportInfo::default());
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, 400.0));
        let raw = egui::RawInput { viewport_id: viewport, viewports, screen_rect: Some(screen), events, ..Default::default() };
        let mut drawn = None;
        let mut out = ctx.run_ui(raw, |ui| {
            if viewport == egui::ViewportId::ROOT {
                panel_menu_popup(app, ui);
            } else {
                panel_menu_area(app, ui);
            }
            drawn = ui.ctx().memory(|m| m.area_rect(menu_id().with("area")));
        });
        out.textures_delta.clear();
        drawn
    }

    fn window() -> egui::ViewportId {
        egui::ViewportId::from_hash_of("panel-window")
    }

    fn press(pos: egui::Pos2) -> Vec<egui::Event> {
        vec![
            egui::Event::PointerMoved(pos),
            egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE },
        ]
    }

    #[test]
    fn a_floating_panels_menu_is_drawn_in_its_own_window_not_the_main_one() {
        let mut app = EffectcraftApp::new(Session::default());
        let ctx = egui::Context::default();
        open(&ctx, window());
        assert_eq!(pass(&mut app, &ctx, egui::ViewportId::ROOT, 1000.0, vec![]), None, "the main window does not draw it");
        assert!(is_open(&ctx), "and does not drop it");
        let rect = pass(&mut app, &ctx, window(), 1000.0, vec![]).expect("the panel's window draws it");
        assert!((rect.min.x - 20.0).abs() < 1.0, "it opens at the window-local position: {rect:?}");
    }

    #[test]
    fn a_main_window_panels_menu_stays_in_the_main_window() {
        let mut app = EffectcraftApp::new(Session::default());
        let ctx = egui::Context::default();
        open(&ctx, egui::ViewportId::ROOT);
        assert!(pass(&mut app, &ctx, window(), 1000.0, vec![]).is_none());
        assert!(pass(&mut app, &ctx, egui::ViewportId::ROOT, 1000.0, vec![]).is_some());
    }

    #[test]
    fn a_floating_panels_menu_fits_a_window_narrower_than_the_menu() {
        let mut app = EffectcraftApp::new(Session::default());
        let ctx = egui::Context::default();
        open(&ctx, window());
        let rect = pass(&mut app, &ctx, window(), 160.0, vec![]).unwrap();
        assert!(rect.max.x <= 160.5, "the menu fits the 160 pt window: {rect:?}");
        for _ in 0..4 {
            let rect = pass(&mut app, &ctx, window(), 160.0, vec![]).unwrap();
            assert!(rect.min.x >= -0.5 && rect.max.x <= 160.5, "and keeps fitting it: {rect:?}");
        }
    }

    #[test]
    fn the_menu_is_as_wide_as_its_contents_not_the_window() {
        let mut app = EffectcraftApp::new(Session::default());
        let ctx = egui::Context::default();
        open(&ctx, egui::ViewportId::ROOT);
        let first = pass(&mut app, &ctx, egui::ViewportId::ROOT, 1200.0, vec![]).unwrap();
        assert!(first.width() < 400.0, "measured to its contents: {first:?}");
        for _ in 0..4 {
            let rect = pass(&mut app, &ctx, egui::ViewportId::ROOT, 1200.0, vec![]).unwrap();
            assert!((rect.width() - first.width()).abs() < 1.0, "and stays there, pass after pass: {rect:?}, first {first:?}");
        }
    }

    /// Each entry spans the menu with its label at the left edge, and a press past the end of the
    /// label takes it.
    #[test]
    fn the_menus_entries_span_it_with_their_labels_at_the_left() {
        fn labels(shape: &egui::Shape, out: &mut Vec<(String, egui::Rect)>) {
            match shape {
                egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| labels(s, out)),
                egui::Shape::Text(t) => out.push((t.galley.text().to_owned(), t.visual_bounding_rect())),
                _ => {}
            }
        }
        let mut app = EffectcraftApp::new(Session::default());
        let ctx = egui::Context::default();
        open(&ctx, egui::ViewportId::ROOT);
        let menu = (0..3).filter_map(|_| pass(&mut app, &ctx, egui::ViewportId::ROOT, 1200.0, vec![])).last().unwrap();
        let mut texts = vec![];
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1200.0, 400.0));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| panel_menu_popup(&mut app, ui));
        out.shapes.iter().for_each(|c| labels(&c.shape, &mut texts));
        out.textures_delta.clear();
        assert!(texts.len() > 4, "the menu's entries: {texts:?}");
        for (text, rect) in &texts {
            assert!(rect.min.x - menu.min.x < 20.0, "{text:?} starts at the left edge: {rect:?} in {menu:?}");
        }
        let close = texts.iter().find(|(text, _)| text == "Close Panel").expect("the Close Panel entry").1;
        let past = egui::pos2(menu.max.x - 12.0, close.center().y);
        assert!(past.x > close.max.x + 20.0, "past the label's end: {past:?}, {close:?}");
        pass(&mut app, &ctx, egui::ViewportId::ROOT, 1200.0, press(past));
        assert!(is_open(&ctx), "a press inside the menu keeps it open");
        let release = egui::Event::PointerButton { pos: past, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE };
        pass(&mut app, &ctx, egui::ViewportId::ROOT, 1200.0, vec![release]);
        assert!(!is_open(&ctx), "and its release takes the entry");
    }

    #[test]
    fn a_window_narrowed_under_the_open_menu_narrows_the_menu() {
        let mut app = EffectcraftApp::new(Session::default());
        let ctx = egui::Context::default();
        open(&ctx, window());
        for _ in 0..3 {
            pass(&mut app, &ctx, window(), 1000.0, vec![]);
        }
        for _ in 0..3 {
            pass(&mut app, &ctx, window(), 160.0, vec![]);
        }
        let rect = pass(&mut app, &ctx, window(), 160.0, vec![]).unwrap();
        assert!(rect.min.x >= -0.5 && rect.max.x <= 160.5, "the menu follows the window: {rect:?}");
    }

    /// A long translation (here French) makes the menu wider than its minimum.
    #[test]
    fn a_window_widened_under_the_open_menu_gives_the_labels_their_room_back() {
        crate::i18n::set_current("fr");
        let mut app = EffectcraftApp::new(Session::default());
        let ctx = egui::Context::default();
        ctx.set_embed_viewports(false);
        open(&ctx, window());
        let wide = (0..3).filter_map(|_| pass(&mut app, &ctx, window(), 1000.0, vec![])).last().unwrap();
        let narrow = (0..3).filter_map(|_| pass(&mut app, &ctx, window(), 160.0, vec![])).last().unwrap();
        let again = (0..3).filter_map(|_| pass(&mut app, &ctx, window(), 1000.0, vec![])).last().unwrap();
        crate::i18n::set_current("en");
        assert!(narrow.width() < wide.width(), "it fits the narrow window: {narrow:?}, wide {wide:?}");
        assert!((again.width() - wide.width()).abs() < 1.0, "back to its own width: {again:?}, first {wide:?}");
    }

    #[test]
    fn each_opening_measures_the_menu_afresh() {
        let mut app = EffectcraftApp::new(Session::default());
        let ctx = egui::Context::default();
        open(&ctx, window());
        let wide = (0..3).filter_map(|_| pass(&mut app, &ctx, window(), 1000.0, vec![])).last().unwrap();
        // the same menu, opened while the window is narrow, wraps to fit...
        ctx.data_mut(|d| d.remove::<OpenPanelMenu>(menu_id()));
        pass(&mut app, &ctx, window(), 160.0, vec![]);
        open(&ctx, window());
        let narrow = (0..3).filter_map(|_| pass(&mut app, &ctx, window(), 160.0, vec![])).last().unwrap();
        assert!(narrow.width() < wide.width(), "it fits the narrow window: {narrow:?}, wide {wide:?}");
        // ...and doesn't keep that size when it next opens with room
        ctx.data_mut(|d| d.remove::<OpenPanelMenu>(menu_id()));
        pass(&mut app, &ctx, window(), 1000.0, vec![]);
        open(&ctx, window());
        let again = (0..3).filter_map(|_| pass(&mut app, &ctx, window(), 1000.0, vec![])).last().unwrap();
        assert!((again.width() - wide.width()).abs() < 1.0, "back to its own width: {again:?}, first {wide:?}");
    }

    #[test]
    fn a_press_in_another_window_closes_a_floating_panels_menu() {
        let mut app = EffectcraftApp::new(Session::default());
        let ctx = egui::Context::default();
        open(&ctx, window());
        pass(&mut app, &ctx, window(), 1000.0, vec![]);
        assert!(is_open(&ctx));
        pass(&mut app, &ctx, egui::ViewportId::ROOT, 1000.0, press(egui::pos2(600.0, 300.0)));
        assert!(!is_open(&ctx), "a click in the main window dismisses it");
    }

    #[test]
    fn a_menu_left_in_a_closed_window_is_dropped() {
        let ctx = egui::Context::default();
        let other = egui::ViewportId::from_hash_of("other-window");
        open(&ctx, window());
        crate::dock_ui::drop_menu_of_closed_window(&ctx, &[other]);
        assert!(!is_open(&ctx), "its window is gone");
        open(&ctx, window());
        crate::dock_ui::drop_menu_of_closed_window(&ctx, &[window()]);
        assert!(is_open(&ctx), "its window is still there");
        open(&ctx, egui::ViewportId::ROOT);
        crate::dock_ui::drop_menu_of_closed_window(&ctx, &[]);
        assert!(is_open(&ctx), "the main window is always there");
    }
}
