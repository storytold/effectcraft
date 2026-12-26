//! Quick Launcher: the floating search-and-capture window (Ctrl+Space / Cmd+Space), its snapshot
//! gallery and its settings screen (activation shortcut and favorite shortcuts).
//!
//! With a layer selected the launcher shows the search field and compatible effects, plug-ins
//! and presets (favorites first); without a layer it shows only the tool icons and "No layer is
//! selected." It has no title bar or close buttons: a click outside closes it. The camera icon
//! captures the current frame at full composition resolution, the gallery icon opens the
//! snapshot gallery (export, delete, copy to clipboard) and the gear opens the settings.
//!
//! Automation ids: `launcher.search`, `launcher.capture`, `launcher.gallery`,
//! `launcher.saveFrame`, `launcher.settings`, `launcher.result.<n>`, `launcher.result.<n>.star`,
//! `launcher.gallery.export`, `.delete`, `.copy`, `.item.<n>`, `.close`,
//! `launcher.settings.activation`, `.favorite.<n>.shortcut`, `.favorite.<n>.remove`, `.close`.

use std::collections::HashMap;

use effectcraft_engine::launcher::Hit;
use effectcraft_engine::launcher::gallery::Capture;
use egui::{Align2, Color32, Rect, Sense, Stroke, StrokeKind, pos2, vec2};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::i18n::{tr, tr_args};
use crate::icons::{self, Icon};
use crate::theme::Tokens;
use crate::{Dialog, EffectcraftApp, a11y, widgets};

const LAUNCHER_WIDTH: f32 = 540.0;
const ROW_H: f32 = 31.0;

/// UI state of the launcher windows (in `DialogState`).
#[derive(Clone, Debug, Default)]
pub struct LauncherState {
    pub query: String,
    pub selected: usize,
    pub focus_on_open: bool,
    /// The widget that had the keyboard before the launcher windows opened.
    pub return_focus: Option<egui::Id>,
    /// The shortcut being edited in the settings builder, if any.
    pub editing: Option<ShortcutDraft>,
    /// A confirmation or error shown by the settings screen on its next frame.
    pub message: Option<String>,
    /// Bumped whenever the result list must start at the top again (the launcher opens, the
    /// query changes, a favorite moves): it gives the result ScrollArea a fresh id, so no scroll
    /// offset from the previous list carries over and clips the first rows.
    pub scroll_generation: u64,
    pub gallery_selected: Option<String>,
    /// The keyboard moved the gallery selection while its row was off screen: focus it once
    /// the row has been scrolled into the visible range.
    pub gallery_focus_pending: bool,
}

/// Which shortcut the settings builder edits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShortcutTarget {
    Activation,
    Favorite(usize),
}

/// The settings screen's shortcut builder: selectable Ctrl / Win / Alt / Shift buttons and one
/// letter or digit, so a shortcut has two or three keys and is only saved when valid and unused.
#[derive(Clone, Debug)]
pub struct ShortcutDraft {
    pub target: ShortcutTarget,
    /// For a favorite draft, the target it edits, so the draft follows the favorite when its
    /// list position shifts after a removal (or closes when that favorite is removed).
    pub favorite_target: Option<Value>,
    /// Ctrl, Win (Cmd on macOS), Alt, Shift.
    pub mods: [bool; 4],
    pub key: String,
    pub error: Option<String>,
}

impl ShortcutDraft {
    fn new(target: ShortcutTarget) -> ShortcutDraft {
        ShortcutDraft { target, favorite_target: None, mods: [false; 4], key: String::new(), error: None }
    }
}

fn launcher_dialog(d: Option<Dialog>) -> bool {
    matches!(d, Some(Dialog::QuickLauncher | Dialog::QuickGallery | Dialog::QuickLauncherSettings))
}

fn remember_focus(app: &mut EffectcraftApp, ctx: &egui::Context) {
    if !launcher_dialog(app.dialog) {
        app.dialog_state.launcher.return_focus = ctx.memory(|m| m.focused());
    }
}

/// Open the launcher with `query` (empty: favorites or the hint).
pub fn open(app: &mut EffectcraftApp, ctx: &egui::Context, query: &str) {
    remember_focus(app, ctx);
    let st = &mut app.dialog_state.launcher;
    st.query = query.to_string();
    st.selected = 0;
    st.focus_on_open = true;
    st.editing = None;
    st.scroll_generation = st.scroll_generation.wrapping_add(1);
    app.dialog = Some(Dialog::QuickLauncher);
}

/// Open the snapshot gallery.
pub fn open_gallery(app: &mut EffectcraftApp, ctx: &egui::Context) {
    remember_focus(app, ctx);
    app.dialog_state.launcher.gallery_selected = None;
    app.dialog_state.launcher.gallery_focus_pending = false;
    app.dialog_state.launcher.editing = None;
    app.dialog_state.launcher.message = None;
    // Start from fresh files: captures can change between visits.
    ctx.data_mut(|d| d.remove::<HashMap<String, egui::TextureHandle>>(texture_cache_id()));
    app.dialog = Some(Dialog::QuickGallery);
}

/// Open the Quick Launcher settings.
pub fn open_settings(app: &mut EffectcraftApp, ctx: &egui::Context) {
    remember_focus(app, ctx);
    app.dialog_state.launcher.editing = None;
    app.dialog_state.launcher.message = None;
    app.dialog = Some(Dialog::QuickLauncherSettings);
}

/// Close any open Quick Launcher window and give the keyboard focus back.
pub fn close(app: &mut EffectcraftApp, ctx: &egui::Context) {
    if !launcher_dialog(app.dialog) {
        return;
    }
    if app.dialog == Some(Dialog::QuickGallery) {
        ctx.data_mut(|d| d.remove::<HashMap<String, egui::TextureHandle>>(texture_cache_id()));
    }
    app.dialog = None;
    app.dialog_state.launcher.editing = None;
    if let Some(id) = app.dialog_state.launcher.return_focus.take() {
        ctx.memory_mut(|m| m.request_focus(id));
    }
}

/// `true` while the settings screen edits a shortcut (Escape closes the builder, not the whole
/// settings dialog).
pub fn recording(app: &EffectcraftApp) -> bool {
    app.dialog == Some(Dialog::QuickLauncherSettings) && app.dialog_state.launcher.editing.is_some()
}

fn search_id() -> egui::Id {
    egui::Id::unique("quick-launcher-search")
}

fn result_id(index: usize) -> egui::Id {
    egui::Id::unique("quick-launcher-result").with(index)
}

fn result_key_filter() -> egui::EventFilter {
    egui::EventFilter { vertical_arrows: true, ..Default::default() }
}

fn search_hits(session: &mut effectcraft_engine::Session, query: &str) -> Vec<Hit> {
    let limit = session.launcher.max_results.clamp(effectcraft_engine::launcher::MIN_RESULTS, effectcraft_engine::launcher::MAX_RESULTS);
    let mut hits = effectcraft_engine::launcher::search_visible(session, query, limit);
    // The list is grouped: Effects first (with plug-ins), then Presets. The sort is stable, so
    // favorites and match scores keep their order inside each group.
    hits.sort_by_key(|h| h.kind == "preset");
    hits
}

#[derive(Clone, Debug)]
enum BarAction {
    Capture,
    Gallery,
    SaveFrame,
    Settings,
}

#[derive(Clone, Debug)]
enum LauncherAction {
    Bar(BarAction),
    Apply(Hit),
    ToggleFavorite { target: Value, name: String, on: bool },
}

fn hit_display_name(hit: &Hit) -> String {
    if hit.kind != "preset"
        && let effectcraft_engine::launcher::Target::Effect(id) = &hit.target
    {
        return crate::i18n::effects::name(id, &hit.name).to_string();
    }
    hit.name.clone()
}

/// Result groups: effects and plug-ins (blue dot), presets (red dot).
fn section_info(hit: &Hit) -> (&'static str, Color32) {
    if hit.kind == "preset" { ("presets", Color32::from_rgb(0xe5, 0x53, 0x4b)) } else { ("effects", Color32::from_rgb(0x3b, 0x82, 0xf6)) }
}

/// One frame of the Quick Launcher overlay.
pub fn show_launcher(app: &mut EffectcraftApp, ctx: &egui::Context, t: &Tokens) {
    let has_selection = effectcraft_engine::launcher::selected_profile(&app.session).any;
    let old_query = app.dialog_state.launcher.query.clone();
    let mut q = old_query.clone();
    let mut sel = app.dialog_state.launcher.selected;
    let mut focus_on_open = app.dialog_state.launcher.focus_on_open;
    let mut scroll_generation = app.dialog_state.launcher.scroll_generation;
    let mut action: Option<LauncherAction> = None;

    // Where the keyboard is now, and the vertical navigation keys, are read before drawing the
    // bar so the search field can take the focus back when Up leaves the first result.
    let focused = ctx.memory(|m| m.focused());
    let hits_before = if has_selection { search_hits(&mut app.session, &old_query) } else { Vec::new() };
    let focused_result = (0..hits_before.len()).find(|&i| focused == Some(result_id(i)));
    let nav_allowed = focused.is_none() || focused == Some(search_id()) || focused_result.is_some();
    let (down, up) =
        if has_selection && nav_allowed { ctx.input(|i| (i.key_pressed(egui::Key::ArrowDown), i.key_pressed(egui::Key::ArrowUp))) } else { (false, false) };
    let last = hits_before.len().saturating_sub(1);
    let old_sel = focused_result.unwrap_or(sel.min(last));
    sel = if down && focused_result.is_none() {
        0
    } else if down {
        (old_sel + 1).min(last)
    } else if up {
        old_sel.saturating_sub(1)
    } else {
        old_sel
    };
    let return_to_search = up && focused_result == Some(0);
    let focus_result = has_selection && (down || (up && focused_result.is_some_and(|i| i > 0)));
    if has_selection && !hits_before.is_empty() && (focus_result || return_to_search) {
        // The launcher handles these arrows itself even when egui scheduled a focus move.
        ctx.memory_mut(|m| m.move_focus(egui::FocusDirection::None));
    }

    let id = egui::Id::unique("quick-launcher");
    let width = LAUNCHER_WIDTH.min((ctx.content_rect().width() - 16.0).max(280.0));
    let area = egui::Modal::default_area(id).anchor(Align2::CENTER_CENTER, vec2(0.0, -32.0));
    let response = egui::Modal::new(id)
        .area(area)
        .backdrop_color(Color32::TRANSPARENT)
        .frame(egui::Frame::window(&ctx.style_of(ctx.theme())).fill(t.panel_bg).stroke(Stroke::new(1.0, t.separator)).inner_margin(egui::Margin::same(0)))
        .show(ctx, |ui| {
            ui.set_width(width);
            ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
            let (bar_rect, _) = ui.allocate_exact_size(vec2(width, 46.0), Sense::hover());
            let mut bar = BarView { t, has_selection, q: &mut q, want_search_focus: focus_on_open || return_to_search, focus_on_open: &mut focus_on_open };
            draw_bar(app, ui, bar_rect, &mut bar, &mut action);

            if !has_selection {
                draw_no_layer(app, ui, bar_rect, t);
                return;
            }

            let query_changed = q != old_query;
            let hits = if query_changed { search_hits(&mut app.session, &q) } else { hits_before };
            if query_changed {
                sel = 0;
                scroll_generation = scroll_generation.wrapping_add(1);
            }
            let last = hits.len().saturating_sub(1);
            sel = sel.min(last);
            let result_key_filter = result_key_filter();
            let view = ResultsView {
                t,
                hits: &hits,
                favorites_only: q.trim().is_empty(),
                sel,
                focus_result: focus_result && !query_changed,
                result_key_filter: &result_key_filter,
                scroll_generation,
            };
            draw_results(app, ui, bar_rect, &view, &mut action);

            if action.is_none()
                && !hits.is_empty()
                && ctx.input(|i| i.key_pressed(egui::Key::Enter))
                && let Some(hit) = hits.get(sel)
            {
                action = Some(LauncherAction::Apply(hit.clone()));
            }
        });

    app.dialog_state.launcher.query = q;
    app.dialog_state.launcher.selected = sel;
    app.dialog_state.launcher.focus_on_open = focus_on_open;
    app.dialog_state.launcher.scroll_generation = scroll_generation;

    if let Some(act) = action {
        apply_launcher_action(app, ctx, act);
    } else if response.backdrop_response.clicked() {
        close(app, ctx);
    }
}

/// What the launcher's top bar draws and edits this frame.
struct BarView<'a> {
    t: &'a Tokens,
    has_selection: bool,
    q: &'a mut String,
    want_search_focus: bool,
    focus_on_open: &'a mut bool,
}

fn draw_bar(app: &mut EffectcraftApp, ui: &mut egui::Ui, rect: Rect, view: &mut BarView<'_>, action: &mut Option<LauncherAction>) {
    let BarView { t, has_selection, q, want_search_focus, focus_on_open } = view;
    let (t, has_selection) = (*t, *has_selection);
    let ctx = ui.ctx().clone();
    let p = ui.painter().clone();
    // Every toolbar icon and the logo share one 28×28 box on the same centre line: equal top and
    // bottom margins (9 px in the 46 px bar), a 10 px left margin before the first control and
    // the same 10 px right margin after the logo.
    let icon_w = 28.0;
    let logo_gap = 8.0;
    let right_padding = 10.0;
    let icons_start = if has_selection { rect.max.x - (icon_w * 4.0 + logo_gap + icon_w + right_padding) } else { rect.min.x + right_padding };

    if has_selection {
        let search_rect = Rect::from_min_max(pos2(rect.min.x + 10.0, rect.min.y + 7.0), pos2(icons_start - 8.0, rect.max.y - 7.0));
        icons::paint(&p, Rect::from_center_size(pos2(search_rect.min.x + 9.0, search_rect.center().y), vec2(18.0, 18.0)), Icon::Search, t.text_dim);
        // The search text, the search icon, the tool buttons and the logo all share the bar's
        // vertical centre line (28 px tall boxes, 9 px above and below).
        let field_rect = Rect::from_min_max(pos2(search_rect.min.x + 28.0, rect.center().y - 14.0), pos2(search_rect.max.x, rect.center().y + 14.0));
        let sid = search_id();
        let hint = tr("Search effects, presets and plug-ins");
        let edit = egui::TextEdit::singleline(&mut **q)
            .id(sid)
            .frame(egui::Frame::NONE)
            .hint_text(hint)
            .font(Tokens::ui(15.0))
            .desired_width(field_rect.width())
            .align(Align2::LEFT_CENTER)
            .margin(egui::Margin::symmetric(2, 0));
        let resp = ui.put(field_rect, edit);
        ctx.accesskit_node_builder(resp.id, |node| node.set_label(hint));
        if *want_search_focus && ui.is_visible() {
            ctx.memory_mut(|m| {
                m.request_focus_with_filter(sid, egui::EventFilter { horizontal_arrows: true, vertical_arrows: true, ..Default::default() });
            });
            **focus_on_open = false;
        }
        app.auto.add_response("launcher.search", &resp, hint);
    }

    let icons = [
        (Icon::Snapshot, "Capture frame to Snapshots", "launcher.capture", BarAction::Capture),
        (Icon::Gallery, "Snapshots", "launcher.gallery", BarAction::Gallery),
        (Icon::Download, "Save Frame As...", "launcher.saveFrame", BarAction::SaveFrame),
        (Icon::Gear, "Quick Launcher Settings", "launcher.settings", BarAction::Settings),
    ];
    for (i, (icon, label, auto_id, act)) in icons.iter().enumerate() {
        let r = Rect::from_min_size(pos2(icons_start + icon_w * i as f32, rect.center().y - icon_w * 0.5), vec2(icon_w, icon_w));
        let resp = widgets::icon_button(ui, r, *icon, false, t, egui::Id::unique(*auto_id));
        let transl = tr(label);
        a11y::button(&resp, transl, true);
        let resp = resp.on_hover_text(transl);
        app.auto.add_response(auto_id, &resp, label);
        let keyed = resp.has_focus() && ctx.input(|inp| inp.key_pressed(egui::Key::Enter) || inp.key_pressed(egui::Key::Space));
        if keyed {
            ctx.input_mut(|inp| {
                inp.consume_key(egui::Modifiers::NONE, egui::Key::Enter);
                inp.consume_key(egui::Modifiers::NONE, egui::Key::Space);
            });
        }
        if resp.clicked() || keyed {
            *action = Some(LauncherAction::Bar((*act).clone()));
        }
    }
    let logo_rect = Rect::from_min_size(pos2(icons_start + icon_w * 4.0 + logo_gap, rect.center().y - icon_w * 0.5), vec2(icon_w, icon_w));
    crate::header::paint_logo(&p, logo_rect);
}

fn draw_no_layer(app: &mut EffectcraftApp, ui: &mut egui::Ui, bar_rect: Rect, t: &Tokens) {
    let (line_rect, _) = ui.allocate_exact_size(vec2(bar_rect.width(), 1.0), Sense::hover());
    ui.painter().hline(line_rect.x_range(), line_rect.center().y, Stroke::new(1.0, t.separator));
    let (msg_rect, resp) = ui.allocate_exact_size(vec2(bar_rect.width(), 38.0), Sense::hover());
    ui.painter().rect_filled(msg_rect, 0.0, t.field_bg);
    ui.painter().text(pos2(msg_rect.min.x + 16.0, msg_rect.center().y), Align2::LEFT_CENTER, tr("No layer is selected."), Tokens::ui(14.0), t.text_dim);
    a11y::role_name(&resp, egui::accesskit::Role::Label, tr("No layer is selected."));
    app.auto.add("launcher.noLayer", msg_rect, "No layer is selected.");
}

/// The result list's inputs for one frame.
struct ResultsView<'a> {
    t: &'a Tokens,
    hits: &'a [Hit],
    favorites_only: bool,
    sel: usize,
    focus_result: bool,
    result_key_filter: &'a egui::EventFilter,
    scroll_generation: u64,
}

fn draw_results(app: &mut EffectcraftApp, ui: &mut egui::Ui, bar_rect: Rect, view: &ResultsView<'_>, action: &mut Option<LauncherAction>) {
    let ResultsView { t, hits, favorites_only, sel, focus_result, result_key_filter, scroll_generation } = view;
    let (t, favorites_only, sel, focus_result, result_key_filter, scroll_generation) =
        (*t, *favorites_only, *sel, *focus_result, *result_key_filter, *scroll_generation);
    let hits: &[Hit] = hits;
    let ctx = ui.ctx().clone();
    let (line_rect, _) = ui.allocate_exact_size(vec2(bar_rect.width(), 1.0), Sense::hover());
    ui.painter().hline(line_rect.x_range(), line_rect.center().y, Stroke::new(1.0, t.separator));

    if hits.is_empty() {
        let msg = if !favorites_only {
            tr("No compatible matches.")
        } else if app.session.launcher.favorites.is_empty() {
            tr("No favorites yet. Type to search effects, presets and plug-ins.")
        } else {
            tr("No favorites apply to the selected layer. Type to search compatible items.")
        };
        let (r, _) = ui.allocate_exact_size(vec2(bar_rect.width(), 46.0), Sense::hover());
        ui.painter().text(pos2(r.min.x + 24.0, r.center().y), Align2::LEFT_CENTER, msg, Tokens::ui(13.0), t.text_dim);
        return;
    }

    // The list's height follows its content up to 334 px. Giving the ScrollArea that explicit
    // height (min_scrolled_height) lets the auto-sized modal grow or shrink when hits or the
    // "Results shown per search" setting change; without it egui caps the list at the modal's
    // previous height and shows only a row or two.
    let mut groups = 0usize;
    let mut last_group = "";
    for hit in hits {
        let (group, _) = section_info(hit);
        if group != last_group {
            groups += 1;
            last_group = group;
        }
    }
    let content_h = hits.len() as f32 * ROW_H + groups as f32 * 22.0;
    let visible_h = (content_h + 4.0).min(334.0);
    let results = egui::ScrollArea::vertical()
        .id_salt(("quick-launcher-results", scroll_generation))
        .min_scrolled_height(visible_h)
        .max_height(visible_h)
        .auto_shrink([false, true])
        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
        .show(ui, |ui| {
            ui.set_width(bar_rect.width());
            ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
            let p = ui.painter().clone();
            let mut last_section = String::new();
            for (i, hit) in hits.iter().enumerate() {
                let (group, dot) = section_info(hit);
                if group != last_section {
                    let (hr, _) = ui.allocate_exact_size(vec2(bar_rect.width(), 22.0), Sense::hover());
                    p.circle_filled(pos2(hr.min.x + 17.0, hr.center().y), 3.5, dot);
                    let label = if group == "effects" { tr("Effects") } else { tr("Presets") };
                    p.text(pos2(hr.min.x + 28.0, hr.center().y), Align2::LEFT_CENTER, label, Tokens::ui(11.0), t.text_dim);
                    app.auto.add(&format!("launcher.section.{group}"), hr, label);
                    last_section = group.to_string();
                }
                let (row_rect, _) = ui.allocate_exact_size(vec2(bar_rect.width(), ROW_H), Sense::hover());
                let resp = ui.interact(row_rect, result_id(i), Sense::click());
                if focus_result && i == sel && ui.is_visible() {
                    ctx.memory_mut(|m| m.request_focus_with_filter(resp.id, *result_key_filter));
                } else if resp.has_focus() {
                    ctx.memory_mut(|m| {
                        if m.focus_lock_filter().is_none_or(|f| !f.vertical_arrows) {
                            m.request_focus_with_filter(resp.id, *result_key_filter);
                        }
                    });
                }
                let selected = i == sel;
                if selected || resp.hovered() {
                    p.rect_filled(row_rect, 0.0, if selected { t.row_selected } else { t.hover });
                }
                if selected {
                    let marker = Rect::from_min_size(row_rect.min + vec2(0.0, 3.0), vec2(3.0, row_rect.height() - 6.0));
                    p.rect_filled(marker, 1.0, t.accent);
                }
                let name = hit_display_name(hit);
                let star_rect = Rect::from_center_size(pos2(row_rect.max.x - 20.0, row_rect.center().y), vec2(24.0, 24.0));
                let text_right = star_rect.min.x - 8.0;
                if hit.favorite && !hit.shortcut.is_empty() {
                    p.text(
                        pos2(text_right, row_rect.center().y),
                        Align2::RIGHT_CENTER,
                        crate::menus::shortcut_text(&hit.shortcut),
                        Tokens::ui(11.0),
                        t.text_dim,
                    );
                }
                let max_text_w = (text_right - (row_rect.min.x + 24.0) - 8.0).max(20.0);
                widgets::text_fit(&p, pos2(row_rect.min.x + 24.0, row_rect.center().y), Align2::LEFT_CENTER, &name, Tokens::ui(13.0), max_text_w, t.text);

                if resp.has_focus() {
                    p.rect_stroke(row_rect.shrink(0.5), 0.0, Stroke::new(1.0, t.text), StrokeKind::Inside);
                }
                let label = format!("{name}, {}", hit.category);
                resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, selected, &label));
                app.auto.add_response(&format!("launcher.result.{i}"), &resp, &label);

                // Favorite star.
                let star_resp = ui.interact(star_rect, egui::Id::unique("quick-launcher-star").with(i), Sense::click());
                let gold = Color32::from_rgb(0xe8, 0xc0, 0x40);
                if star_resp.hovered() {
                    p.rect_filled(star_rect, 4.0, t.hover);
                }
                let show = hit.favorite || resp.hovered() || selected || star_resp.has_focus();
                if show {
                    let col = if hit.favorite {
                        gold
                    } else if star_resp.hovered() {
                        t.icon_active
                    } else {
                        t.text_faint
                    };
                    icons::paint(&p, star_rect.shrink(5.0), if hit.favorite { Icon::StarFilled } else { Icon::Star }, col);
                }
                if star_resp.has_focus() {
                    widgets::focus_outline(ui, &star_resp, t);
                }
                let star_label = if hit.favorite { tr("Remove from Favorites") } else { tr("Add to Favorites") };
                a11y::button(&star_resp, &format!("{star_label}: {name}"), true);
                app.auto.add_response(&format!("launcher.result.{i}.star"), &star_resp, &format!("{star_label}: {name}"));

                let star_keyed = star_resp.has_focus() && ctx.input(|inp| inp.key_pressed(egui::Key::Enter) || inp.key_pressed(egui::Key::Space));
                if star_keyed {
                    ctx.input_mut(|inp| {
                        inp.consume_key(egui::Modifiers::NONE, egui::Key::Enter);
                        inp.consume_key(egui::Modifiers::NONE, egui::Key::Space);
                    });
                }
                if star_resp.clicked() || star_keyed {
                    if let Ok(v) = serde_json::to_value(&hit.target) {
                        *action = Some(LauncherAction::ToggleFavorite { target: v, name: name.clone(), on: !hit.favorite });
                    }
                } else if resp.clicked() {
                    *action = Some(LauncherAction::Apply(hit.clone()));
                }
                if focus_result && i == sel {
                    ui.scroll_to_rect(row_rect, None);
                }
            }
            // A little breathing room under the last row, clear of the rounded bottom corners.
            ui.add_space(4.0);
        });
    app.auto.add("launcher.results", results.inner_rect, "Results");
}

fn apply_launcher_action(app: &mut EffectcraftApp, ctx: &egui::Context, action: LauncherAction) {
    match action {
        LauncherAction::Bar(BarAction::Capture) => {
            if let Err(e) = crate::menus::invoke(app, ctx, "quickLauncher.capture", json!({})) {
                app.ui.status = e;
            }
        }
        LauncherAction::Bar(BarAction::Gallery) => open_gallery(app, ctx),
        LauncherAction::Bar(BarAction::SaveFrame) => {
            close(app, ctx);
            if let Err(e) = crate::menus::invoke(app, ctx, "comp.saveFrameAs", json!({})) {
                app.ui.status = e;
            }
        }
        LauncherAction::Bar(BarAction::Settings) => open_settings(app, ctx),
        LauncherAction::Apply(hit) => {
            let Ok(target) = serde_json::to_value(&hit.target) else { return };
            match crate::menus::invoke(app, ctx, "quickLauncher.apply", json!({"target": target})) {
                Ok(applied) => {
                    crate::panels::effect_controls::choose_files_after_apply(app, &applied["result"]);
                    app.ui.status = format!("{} {}", tr("Applied"), hit_display_name(&hit));
                    close(app, ctx);
                }
                Err(e) => app.ui.status = e,
            }
        }
        LauncherAction::ToggleFavorite { target, name, on } => {
            if let Err(e) = crate::menus::invoke(app, ctx, "quickLauncher.favorite", json!({"target": target, "value": on})) {
                app.ui.status = e;
            } else {
                app.ui.status = format!("{} {}", name, tr(if on { "added to Favorites" } else { "removed from Favorites" }));
                app.dialog_state.launcher.selected = 0;
                app.dialog_state.launcher.scroll_generation = app.dialog_state.launcher.scroll_generation.wrapping_add(1);
            }
        }
    }
}

// ---------------------------------------------------------------- snapshot gallery

#[derive(Clone, Debug)]
enum GalleryAction {
    Export(String),
    Delete(String),
    Copy(String),
    Close,
}

fn timecode_at(time: f64, fps: f64) -> String {
    let fps = if fps > 0.0 { fps } else { 30.0 };
    let t = time.max(0.0);
    let whole = t.floor();
    let total = whole as i64;
    let (h, m, s) = (total / 3600, (total % 3600) / 60, total % 60);
    let frames = (((t - whole) * fps).round() as i64).max(0);
    format!("{h:02}:{m:02}:{s:02}:{frames:02}")
}

/// One frame of the snapshot gallery window.
pub fn show_gallery(app: &mut EffectcraftApp, ctx: &egui::Context, t: &Tokens) {
    let val = app.session.execute("quickLauncher.gallery", json!({})).unwrap_or(Value::Null);
    let folder = val["folder"].as_str().unwrap_or("").to_string();
    let captures: Vec<Capture> = serde_json::from_value(val["captures"].clone()).unwrap_or_default();
    let mut selected = app.dialog_state.launcher.gallery_selected.clone();
    if selected.as_ref().is_none_or(|f| !captures.iter().any(|c| &c.file == f)) {
        selected = captures.first().map(|c| c.file.clone());
    }
    let selected_index = selected.as_ref().and_then(|f| captures.iter().position(|c| &c.file == f));
    let mut action: Option<GalleryAction> = None;

    // Keyboard: Up / Down select, Delete removes, Cmd/Ctrl+C copies. A native copy arrives as
    // `Event::Copy` (not a pressed C key); the dialog skips the app's key dispatcher.
    let (up, down, delete, copy) = ctx.input(|i| {
        (
            i.key_pressed(egui::Key::ArrowUp),
            i.key_pressed(egui::Key::ArrowDown),
            i.key_pressed(egui::Key::Delete),
            i.events.iter().any(|e| matches!(e, egui::Event::Copy)) || (i.modifiers.command && i.key_pressed(egui::Key::C)),
        )
    });
    let mut focus_list_row = false;
    if let Some(i) = selected_index {
        if down && i + 1 < captures.len() {
            selected = Some(captures[i + 1].file.clone());
            focus_list_row = true;
        } else if up && i > 0 {
            selected = Some(captures[i - 1].file.clone());
            focus_list_row = true;
        }
    }
    // Delete and Copy act on the selection after this batch's navigation.
    if (delete || copy)
        && let Some(file) = selected.as_ref().and_then(|f| captures.iter().find(|c| &c.file == f)).map(|c| c.file.clone())
    {
        action = Some(if delete { GalleryAction::Delete(file) } else { GalleryAction::Copy(file) });
    }
    let selected_index = selected.as_ref().and_then(|f| captures.iter().position(|c| &c.file == f));
    let focus_selected = selected_index.is_some() && (focus_list_row || app.dialog_state.launcher.gallery_focus_pending);
    let mut focus_given = false;

    super::dialogs::modal_fit(ctx, "Snapshots", vec2(880.0, 560.0), t, |ui, body_h| {
        ui.horizontal(|ui| {
            let has_sel = selected_index.is_some();
            let r = ui.add_enabled(has_sel, egui::Button::new(tr("Export")));
            a11y::button(&r, tr("Export"), has_sel);
            app.auto.add_response("launcher.gallery.export", &r, "Export");
            if r.clicked()
                && let Some(f) = selected.clone()
            {
                action = Some(GalleryAction::Export(f));
            }
            let r = ui.add_enabled(has_sel, egui::Button::new(tr("Delete")));
            a11y::button(&r, tr("Delete"), has_sel);
            app.auto.add_response("launcher.gallery.delete", &r, "Delete");
            if r.clicked()
                && let Some(f) = selected.clone()
            {
                action = Some(GalleryAction::Delete(f));
            }
            let r = ui.add_enabled(has_sel, egui::Button::new(tr("Copy")));
            a11y::button(&r, tr("Copy"), has_sel);
            app.auto.add_response("launcher.gallery.copy", &r, "Copy");
            if r.clicked()
                && let Some(f) = selected.clone()
            {
                action = Some(GalleryAction::Copy(f));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(egui::RichText::new(tr_args("{} snapshots", &[&captures.len()])).color(t.text_dim).small());
            });
        });
        ui.separator();
        let content_h = (body_h - 78.0).max(120.0);
        ui.allocate_ui_with_layout(vec2(ui.available_width(), content_h), egui::Layout::left_to_right(egui::Align::Min), |ui| {
            // Capture list with thumbnails.
            ui.allocate_ui_with_layout(vec2(184.0, content_h), egui::Layout::top_down(egui::Align::Min), |ui| {
                ui.set_width(184.0);
                if captures.is_empty() {
                    ui.add_space(8.0);
                    ui.label(egui::RichText::new(tr("No snapshots yet.")).color(t.text_dim).small());
                }
                // Only visible rows are built and decoded, so a large gallery does not reload
                // every thumbnail on each repaint.
                egui::ScrollArea::vertical().id_salt("launcher-gallery-list").max_height(content_h).auto_shrink([false, false]).show_rows(
                    ui,
                    106.0,
                    captures.len(),
                    |ui, range| {
                        // Scroll to a keyboard-selected row even when it is outside the
                        // visible range and so its widget is not built this frame.
                        if focus_selected
                            && let Some(sel) = selected_index
                            && !range.contains(&sel)
                        {
                            let row_h = 106.0 + ui.spacing().item_spacing.y;
                            let top = ui.max_rect().top() + (sel as f32 - range.start as f32) * row_h;
                            let rect = Rect::from_min_size(pos2(ui.max_rect().left(), top), vec2(ui.max_rect().width(), 106.0));
                            ui.scroll_to_rect(rect, None);
                        }
                        for i in range {
                            let Some(cap) = captures.get(i) else { continue };
                            let is_sel = selected.as_deref() == Some(cap.file.as_str());
                            let (row_rect, resp) = ui.allocate_exact_size(vec2(172.0, 106.0), Sense::click());
                            let p = ui.painter();
                            if is_sel || resp.hovered() {
                                p.rect_filled(row_rect, 4.0, if is_sel { t.row_selected } else { t.hover });
                            }
                            let thumb_rect = Rect::from_min_size(row_rect.min + vec2(6.0, 6.0), vec2(160.0, 90.0));
                            let path = std::path::Path::new(&folder).join(&cap.file);
                            if let Some(tex) = texture_for(ctx, &path, "thumb", 160, 90) {
                                paint_fit(p, &tex, thumb_rect);
                            } else {
                                p.rect_filled(thumb_rect, 3.0, t.field_bg);
                            }
                            if is_sel {
                                p.rect_stroke(thumb_rect.expand(1.0), 3.0, Stroke::new(1.5, t.accent), StrokeKind::Outside);
                            }
                            let label = format!("{} — {}", cap.comp, cap.created);
                            resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, is_sel, &label));
                            if resp.has_focus() {
                                widgets::focus_outline(ui, &resp, t);
                            }
                            app.auto.add_response(&format!("launcher.gallery.item.{i}"), &resp, &label);
                            if focus_selected && is_sel {
                                resp.request_focus();
                                ui.scroll_to_rect(row_rect, None);
                                focus_given = true;
                            }
                            if resp.clicked() {
                                selected = Some(cap.file.clone());
                            }
                        }
                    },
                );
            });
            ui.add_space(10.0);
            // Preview and details of the selected capture.
            ui.allocate_ui_with_layout(vec2(ui.available_width(), content_h), egui::Layout::top_down(egui::Align::Min), |ui| {
                let Some(i) = selected.as_ref().and_then(|f| captures.iter().position(|c| &c.file == f)) else {
                    ui.add_space(24.0);
                    ui.label(
                        egui::RichText::new(tr("No snapshots yet. Capture the current frame with the camera button in Quick Launcher.")).color(t.text_dim),
                    );
                    return;
                };
                let Some(cap) = captures.get(i) else { return };
                let header = format!(
                    "{}  •  {}  •  {}  {}×{} @ {:.2} fps  •  {}",
                    cap.project,
                    cap.comp,
                    tr("Full:"),
                    cap.width,
                    cap.height,
                    cap.frame_rate,
                    timecode_at(cap.time, cap.frame_rate)
                );
                widgets::text_fit(
                    ui.painter(),
                    pos2(ui.cursor().left(), ui.cursor().top() + 8.0),
                    Align2::LEFT_CENTER,
                    &header,
                    Tokens::ui(12.0),
                    ui.available_width(),
                    t.text,
                );
                ui.add_space(24.0);
                let preview_h = (content_h - 30.0).max(80.0);
                let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), preview_h), Sense::hover());
                let p = ui.painter();
                p.rect_filled(r, 4.0, t.app_bg);
                let path = std::path::Path::new(&folder).join(&cap.file);
                if let Some(tex) = texture_for(ctx, &path, "preview", 1280, 1280) {
                    let inner = r.shrink(6.0);
                    paint_fit(&p.with_clip_rect(r), &tex, fit_rect(&tex, inner));
                } else {
                    p.text(r.center(), Align2::CENTER_CENTER, tr("The snapshot image could not be read."), Tokens::ui(12.0), t.text_dim);
                }
                let meta = tr_args("Captured {}  •  {}", &[&cap.created, &cap.file]);
                widgets::text_fit(p, pos2(r.min.x, r.max.y - 6.0), Align2::LEFT_BOTTOM, &meta, Tokens::ui(10.5), r.width(), t.text_faint);
            });
        });
        ui.add_space(8.0);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let r = ui.button(tr("Close"));
            app.auto.add_response("launcher.gallery.close", &r, "Close");
            if r.clicked() {
                action = Some(GalleryAction::Close);
            }
        });
    });

    app.dialog_state.launcher.gallery_selected = selected.clone();
    app.dialog_state.launcher.gallery_focus_pending = focus_selected && !focus_given;
    let Some(act) = action else { return };
    match act {
        GalleryAction::Export(file) => {
            // The command asks the host's save dialog (asynchronously on hosts whose blocking
            // desktop portal would freeze the window) and then exports to the picked path.
            if let Err(e) = crate::menus::invoke(app, ctx, "quickLauncher.exportCapture", json!({"name": file})) {
                app.ui.status = e;
            }
        }
        GalleryAction::Delete(file) => {
            if let Err(e) = crate::menus::invoke(app, ctx, "quickLauncher.deleteCaptures", json!({"name": file})) {
                app.ui.status = e;
            } else if app.dialog_state.launcher.gallery_selected.as_deref() == Some(file.as_str()) {
                app.dialog_state.launcher.gallery_selected = None;
            }
        }
        GalleryAction::Copy(file) => {
            if let Err(e) = crate::menus::invoke(app, ctx, "quickLauncher.copyCapture", json!({"name": file})) {
                app.ui.status = e;
            }
        }
        GalleryAction::Close => close(app, ctx),
    }
}

fn texture_cache_id() -> egui::Id {
    egui::Id::unique("quick-launcher-gallery-textures")
}

/// A decoded texture for `path`, downscaled to fit `max_w` × `max_h`, cached in egui temp data.
fn texture_for(ctx: &egui::Context, path: &std::path::Path, mode: &str, max_w: u32, max_h: u32) -> Option<egui::TextureHandle> {
    let cache_id = texture_cache_id();
    let key = format!("{mode}:{}", path.to_string_lossy());
    if let Some(cache) = ctx.data(|d| d.get_temp::<HashMap<String, egui::TextureHandle>>(cache_id))
        && let Some(tex) = cache.get(&key)
    {
        return Some(tex.clone());
    }
    let bytes = std::fs::read(path).ok()?;
    let img = image::load_from_memory(&bytes).ok()?.to_rgba8();
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 {
        return None;
    }
    let scale = (max_w as f32 / w as f32).min(max_h as f32 / h as f32).min(1.0);
    let tex = if scale < 1.0 {
        let tw = ((w as f32 * scale).round() as u32).max(1);
        let th = ((h as f32 * scale).round() as u32).max(1);
        let small = image::imageops::thumbnail(&img, tw, th);
        let ci = egui::ColorImage::from_rgba_unmultiplied([small.width() as usize, small.height() as usize], small.as_raw());
        ctx.load_texture(key.clone(), ci, egui::TextureOptions::LINEAR)
    } else {
        let ci = egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], img.as_raw());
        ctx.load_texture(key.clone(), ci, egui::TextureOptions::LINEAR)
    };
    ctx.data_mut(|d| {
        let mut cache = d.get_temp::<HashMap<String, egui::TextureHandle>>(cache_id).unwrap_or_default();
        if cache.len() > 128 {
            cache.clear();
        }
        cache.insert(key, tex.clone());
        d.insert_temp(cache_id, cache);
    });
    Some(tex)
}

fn fit_rect(tex: &egui::TextureHandle, bounds: Rect) -> Rect {
    let size = tex.size_vec2();
    let scale = (bounds.width() / size.x.max(1.0)).min(bounds.height() / size.y.max(1.0)).max(0.0);
    Rect::from_center_size(bounds.center(), size * scale)
}

fn paint_fit(p: &egui::Painter, tex: &egui::TextureHandle, bounds: Rect) {
    let r = fit_rect(tex, bounds);
    p.image(tex.id(), r, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
}

// ---------------------------------------------------------------- settings

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FavoriteView {
    index: usize,
    target: Value,
    name: String,
    kind: String,
    category: String,
    #[serde(default)]
    shortcut: String,
}

#[derive(Clone, Debug)]
enum SettingsAction {
    SetActivation(String),
    SetFavoriteShortcut { index: usize, title: String, keys: String, expected_target: Option<Value> },
    RemoveFavorite { target: Value, index: usize },
    SetMaxResults(usize),
    Close,
}

fn favorite_kind_label(kind: &str) -> String {
    match kind {
        "plugin" => tr("Plug-in").to_string(),
        "effect" => tr("Effect").to_string(),
        _ => tr("Preset").to_string(),
    }
}

/// A saved shortcut as shown in the settings: builder shortcuts use the Win/Cmd button names,
/// legacy saved shortcuts go through the regular shortcut formatter.
fn shortcut_label(chord: &str) -> String {
    if effectcraft_engine::launcher::parse_chord(chord).is_some() {
        effectcraft_engine::launcher::chord_display(chord)
    } else {
        crate::menus::shortcut_text(chord)
    }
}

fn modifier_labels() -> [&'static str; 4] {
    ["Ctrl", if cfg!(target_os = "macos") { "Cmd" } else { "Win" }, "Alt", "Shift"]
}

fn draft_mods(draft: &ShortcutDraft) -> Vec<&'static str> {
    let mut out = Vec::new();
    for (i, m) in effectcraft_engine::launcher::CHORD_MODIFIERS.iter().enumerate() {
        if draft.mods[i] {
            out.push(*m);
        }
    }
    out
}

fn draft_from_shortcut(target: ShortcutTarget, current: &str, favorite_target: Option<Value>) -> ShortcutDraft {
    let mut draft = ShortcutDraft::new(target);
    draft.favorite_target = favorite_target;
    if let Some((mods, key)) = effectcraft_engine::launcher::parse_chord(current) {
        for m in mods {
            if let Some(i) = effectcraft_engine::launcher::CHORD_MODIFIERS.iter().position(|t| *t == m) {
                draft.mods[i] = true;
            }
        }
        if key != "Space" {
            draft.key = key;
        }
    }
    draft
}

/// The regular shortcut table's chord for a settings-builder combination, used to refuse
/// shortcuts that another command already uses. On Windows/Linux both Ctrl and Win map to the
/// table's portable `Cmd`; on macOS Win is Cmd and Ctrl stays Ctrl.
fn table_chord(mods: &[&str], key: &str) -> String {
    let mut out = String::new();
    if cfg!(target_os = "macos") {
        if mods.contains(&"Ctrl") {
            out.push_str("Ctrl+");
        }
        if mods.contains(&"Win") {
            out.push_str("Cmd+");
        }
    } else if mods.contains(&"Ctrl") || mods.contains(&"Win") {
        out.push_str("Cmd+");
    }
    if mods.contains(&"Alt") {
        out.push_str("Alt+");
    }
    if mods.contains(&"Shift") {
        out.push_str("Shift+");
    }
    out.push_str(key);
    out
}

fn normalized_shortcut(chord: &str) -> Option<String> {
    let (mods, key) = effectcraft_engine::launcher::parse_chord(chord)?;
    effectcraft_engine::launcher::normalize_chord(&mods, &key).ok()
}

/// Validate the shortcut builder: 1 or 2 modifiers plus one letter/digit (2 or 3 keys), and no
/// other command, the activation shortcut or another favorite may already use it.
fn validate_draft(app: &EffectcraftApp, draft: &ShortcutDraft, activation: &str, favorites: &[FavoriteView]) -> Result<String, String> {
    let mods = draft_mods(draft);
    if mods.is_empty() || mods.len() > 2 {
        return Err(tr("Choose 1 or 2 modifiers and one letter or number (2 or 3 keys in total).").to_string());
    }
    let key = draft.key.trim();
    let chord = effectcraft_engine::launcher::normalize_chord(&mods, key).map_err(|_| tr("Type one letter or number in the key box.").to_string())?;
    let shown = effectcraft_engine::launcher::chord_display(&chord);
    let same = |other: &str| normalized_shortcut(other).as_deref() == Some(chord.as_str());
    let taken_by = match draft.target {
        ShortcutTarget::Activation => favorites.iter().find(|f| same(&f.shortcut)).map(|f| f.name.clone()),
        ShortcutTarget::Favorite(index) => {
            if same(activation) {
                Some(tr("the activation shortcut").to_string())
            } else {
                favorites.iter().find(|f| f.index != index && same(&f.shortcut)).map(|f| f.name.clone())
            }
        }
    };
    if let Some(name) = taken_by {
        return Err(tr_args("{} is already in use by {}.", &[&shown, &name]));
    }
    // On Windows/Linux a shortcut with Win is its own physical modifier and never collides with
    // the regular shortcut table (the launcher consumes it first). Ctrl/Cmd, Alt and Shift
    // combinations do.
    let win_is_command = cfg!(target_os = "macos");
    if win_is_command || !mods.contains(&"Win") {
        let table_key = if key.eq_ignore_ascii_case("space") { "Space".to_string() } else { key.to_ascii_uppercase() };
        if crate::menus::chord_conflicts(&app.session, &table_chord(&mods, &table_key), None).is_some() {
            return Err(tr_args("{} is already in use.", &[&shown]));
        }
    }
    Ok(chord)
}

/// The inline shortcut builder: Ctrl / Win(Cmd) / Alt / Shift buttons, a one-character key box,
/// an inline "already in use" notice and Save / Cancel. Returns whether the builder should close.
fn shortcut_editor_ui(
    app: &mut EffectcraftApp,
    ui: &mut egui::Ui,
    draft: &mut ShortcutDraft,
    activation: &str,
    favorites: &[FavoriteView],
    t: &Tokens,
    action: &mut Option<SettingsAction>,
) -> bool {
    let mut close = false;
    let title = match draft.target {
        ShortcutTarget::Activation => tr("Activation shortcut").to_string(),
        ShortcutTarget::Favorite(index) => {
            favorites.iter().find(|f| f.index == index).map(|f| format!("{}: {}", tr("Shortcut"), f.name)).unwrap_or_else(|| tr("Shortcut").to_string())
        }
    };
    egui::Frame::new().fill(t.field_bg).corner_radius(6.0).inner_margin(egui::Margin::same(10)).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(title.clone()).strong());
            ui.label(egui::RichText::new(tr("Choose 1 or 2 modifiers and one letter or number.")).color(t.text_dim).small());
        });
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.label(tr("Modifiers:"));
            let labels = modifier_labels();
            let ids = ["ctrl", "win", "alt", "shift"];
            for (i, label) in labels.iter().enumerate() {
                let r = ui.add(egui::Button::new(*label).selected(draft.mods[i]).min_size(vec2(50.0, 24.0)));
                a11y::choice_button(&r, label, tr("Shortcut modifier"), draft.mods[i]);
                app.auto.add_response(&format!("launcher.settings.editor.{}", ids[i]), &r, label);
                if r.clicked() {
                    draft.mods[i] = !draft.mods[i];
                    draft.error = None;
                }
            }
            ui.add_space(6.0);
            ui.label(tr("Key:"));
            let hint = "A-Z, 0-9";
            let r = ui.add(egui::TextEdit::singleline(&mut draft.key).char_limit(1).desired_width(44.0).align(Align2::CENTER_CENTER).hint_text(hint));
            ui.ctx().accesskit_node_builder(r.id, |node| node.set_label(tr("Key")));
            app.auto.add_response("launcher.settings.editor.key", &r, "Key");
            let cleaned: String = draft.key.chars().filter(|c| c.is_ascii_alphanumeric()).take(1).collect::<String>().to_ascii_uppercase();
            if cleaned != draft.key {
                draft.key = cleaned;
            }
            if r.changed() {
                draft.error = None;
            }
        });
        ui.add_space(4.0);
        let mods = draft_mods(draft);
        let preview = effectcraft_engine::launcher::normalize_chord(&mods, draft.key.trim()).ok().map(|c| effectcraft_engine::launcher::chord_display(&c));
        match &preview {
            Some(p) => {
                ui.label(egui::RichText::new(format!("{}: {p}", tr("Shortcut"))).color(t.text));
            }
            None => {
                ui.label(egui::RichText::new(tr("Select 1 or 2 modifiers and type a letter or number.")).color(t.text_dim).small());
            }
        }
        if let Some(err) = &draft.error {
            ui.label(egui::RichText::new(err).color(t.warning));
        }
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let r = ui.add(egui::Button::new(egui::RichText::new(tr("Save")).strong()).fill(t.accent));
            app.auto.add_response("launcher.settings.editor.save", &r, "Save");
            if r.clicked() {
                match validate_draft(app, draft, activation, favorites) {
                    Ok(chord) => {
                        match draft.target {
                            ShortcutTarget::Activation => *action = Some(SettingsAction::SetActivation(chord)),
                            ShortcutTarget::Favorite(index) => {
                                let title = favorites.iter().find(|f| f.index == index).map(|f| f.name.clone()).unwrap_or_default();
                                *action =
                                    Some(SettingsAction::SetFavoriteShortcut { index, title, keys: chord, expected_target: draft.favorite_target.clone() });
                            }
                        }
                        close = true;
                    }
                    Err(e) => draft.error = Some(e),
                }
            }
            let r = ui.button(tr("Cancel"));
            app.auto.add_response("launcher.settings.editor.cancel", &r, "Cancel");
            if r.clicked() {
                close = true;
            }
            if let ShortcutTarget::Favorite(index) = draft.target
                && favorites.iter().any(|f| f.index == index && !f.shortcut.is_empty())
            {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let r = ui.button(tr("Clear shortcut"));
                    app.auto.add_response("launcher.settings.editor.clear", &r, "Clear shortcut");
                    if r.clicked() {
                        let title = favorites.iter().find(|f| f.index == index).map(|f| f.name.clone()).unwrap_or_default();
                        *action =
                            Some(SettingsAction::SetFavoriteShortcut { index, title, keys: String::new(), expected_target: draft.favorite_target.clone() });
                        close = true;
                    }
                });
            }
        });
    });
    close
}

/// One frame of the Quick Launcher settings screen.
pub fn show_settings(app: &mut EffectcraftApp, ctx: &egui::Context, t: &Tokens) {
    let val = app.session.execute("quickLauncher.settings", json!({})).unwrap_or(Value::Null);
    let activation = val["activation"].as_str().unwrap_or("").to_string();
    let activation_label = shortcut_label(&activation);
    let max_results = val["maxResults"].as_u64().unwrap_or(effectcraft_engine::launcher::DEFAULT_RESULTS as u64) as usize;
    let min_results = val["minResults"].as_u64().unwrap_or(effectcraft_engine::launcher::MIN_RESULTS as u64) as usize;
    let max_allowed = val["maxAllowedResults"].as_u64().unwrap_or(effectcraft_engine::launcher::MAX_RESULTS as u64) as usize;
    let favorites: Vec<FavoriteView> = serde_json::from_value(val["favorites"].clone()).unwrap_or_default();
    let mut editing = app.dialog_state.launcher.editing.clone();
    // A favorite draft follows its target: reindex it when a removal shifts the list, or close
    // it if that favorite is gone, so Save can never land on a successor at the old index.
    let mut cancel_draft = false;
    if let Some(d) = editing.as_mut()
        && matches!(d.target, ShortcutTarget::Favorite(_))
    {
        match d.favorite_target.as_ref().and_then(|t| favorites.iter().find(|f| &f.target == t)) {
            Some(f) => d.target = ShortcutTarget::Favorite(f.index),
            None => cancel_draft = true,
        }
    }
    if cancel_draft {
        editing = None;
    }
    let mut message: Option<String> = app.dialog_state.launcher.message.take();
    let mut action: Option<SettingsAction> = None;

    // Escape while the builder is open closes the builder, not the whole settings dialog.
    if editing.is_some() && ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        ctx.input_mut(|i| {
            i.consume_key(egui::Modifiers::NONE, egui::Key::Escape);
        });
        editing = None;
    }

    let editing_shown = editing.is_some();
    let mut close_editor = false;
    super::dialogs::modal_fit(ctx, "Quick Launcher Settings", vec2(680.0, 560.0), t, |ui, body_h| {
        ui.label(egui::RichText::new(tr("Activation shortcut")).strong());
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.label(tr("Open Quick Launcher:"));
            let r = ui.add(egui::Button::new(egui::RichText::new(activation_label.clone()).strong()).min_size(vec2(170.0, 24.0)));
            a11y::button(&r, tr("Activation shortcut"), true);
            app.auto.add_response("launcher.settings.activation", &r, "Activation shortcut");
            if r.clicked() {
                editing = Some(draft_from_shortcut(ShortcutTarget::Activation, &activation, None));
                message = None;
            }
            ui.label(egui::RichText::new(tr("Choose 1 or 2 modifiers and a letter or number.")).color(t.text_dim).small());
        });
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.label(tr("Results shown per search:"));
            let mut n = max_results as u32;
            let r = ui.add(egui::DragValue::new(&mut n).range(min_results as u32..=max_allowed as u32).speed(0.2));
            a11y::name(&r, tr("Results shown per search"));
            app.auto.add_response("launcher.settings.maxResults", &r, "Results shown per search");
            if r.changed() {
                action = Some(SettingsAction::SetMaxResults(n as usize));
            }
            ui.label(egui::RichText::new(tr_args("{}–{} results", &[&min_results, &max_allowed])).color(t.text_dim).small());
        });
        ui.add_space(10.0);
        ui.separator();
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(tr("Favorites and shortcuts")).strong());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(egui::RichText::new(tr_args("{} favorites", &[&favorites.len()])).color(t.text_dim).small());
            });
        });
        ui.label(
            egui::RichText::new(tr("Favorites appear first in Quick Launcher searches. Give one a shortcut to apply it directly.")).color(t.text_dim).small(),
        );
        ui.add_space(6.0);
        if let Some(msg) = &message {
            ui.label(egui::RichText::new(msg).color(t.warning));
            ui.add_space(4.0);
        }
        if let Some(draft) = editing.as_mut() {
            if shortcut_editor_ui(app, ui, draft, &activation, &favorites, t, &mut action) {
                close_editor = true;
            }
            ui.add_space(6.0);
        }
        let list_h = (body_h - 185.0 - if editing_shown { 142.0 } else { 0.0 }).max(60.0);
        egui::ScrollArea::vertical().id_salt("launcher-settings-favorites").max_height(list_h).auto_shrink([false, true]).show(ui, |ui| {
            if favorites.is_empty() {
                ui.add_space(6.0);
                ui.label(
                    egui::RichText::new(tr("No favorites yet. Open Quick Launcher (Ctrl+Space), search for an effect or preset and click its star."))
                        .color(t.text_dim),
                );
            }
            for fav in &favorites {
                ui.horizontal(|ui| {
                    let gold = Color32::from_rgb(0xe8, 0xc0, 0x40);
                    let (star_r, _) = ui.allocate_exact_size(vec2(18.0, 18.0), Sense::hover());
                    icons::paint(ui.painter(), star_r, Icon::StarFilled, gold);
                    widgets::text_fit(
                        ui.painter(),
                        pos2(ui.cursor().left(), ui.cursor().top() + 9.0),
                        Align2::LEFT_CENTER,
                        &fav.name,
                        Tokens::ui(12.5),
                        190.0,
                        t.text,
                    );
                    ui.add_space(200.0);
                    ui.label(egui::RichText::new(format!("{} · {}", favorite_kind_label(&fav.kind), fav.category)).color(t.text_dim).small());
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let r = ui.button(tr("Remove"));
                        app.auto.add_response(&format!("launcher.settings.favorite.{}.remove", fav.index), &r, &format!("Remove {}", fav.name));
                        if r.clicked() {
                            action = Some(SettingsAction::RemoveFavorite { target: fav.target.clone(), index: fav.index });
                        }
                        let label = if fav.shortcut.is_empty() { tr("Set shortcut").to_string() } else { shortcut_label(&fav.shortcut) };
                        let r = ui.add(egui::Button::new(label).min_size(vec2(118.0, 22.0)));
                        a11y::button(&r, &format!("{}: {}", tr("Shortcut"), fav.name), true);
                        app.auto.add_response(&format!("launcher.settings.favorite.{}.shortcut", fav.index), &r, &format!("Shortcut: {}", fav.name));
                        if r.clicked() {
                            editing = Some(draft_from_shortcut(ShortcutTarget::Favorite(fav.index), &fav.shortcut, Some(fav.target.clone())));
                            message = None;
                        }
                    });
                });
                ui.add_space(3.0);
            }
        });
        ui.add_space(8.0);
        ui.separator();
        ui.add_space(6.0);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let r = ui.button(tr("Close"));
            app.auto.add_response("launcher.settings.close", &r, "Close");
            if r.clicked() {
                action = Some(SettingsAction::Close);
            }
            ui.label(egui::RichText::new(tr("Shortcuts need 2 or 3 keys: 1 or 2 modifiers plus a letter or number.")).color(t.text_faint).small());
        });
    });

    if close_editor {
        editing = None;
    }
    app.dialog_state.launcher.editing = editing;
    let mut next_message = message;
    match action {
        None => {}
        Some(SettingsAction::SetActivation(chord)) => {
            next_message = Some(match app.session.execute("quickLauncher.setActivation", json!({"keys": chord})) {
                Ok(_) => tr("Activation shortcut saved.").to_string(),
                Err(e) => e.to_string(),
            });
        }
        Some(SettingsAction::SetFavoriteShortcut { index, title, keys, expected_target }) => {
            let mut params = json!({"index": index, "keys": keys});
            if let Some(target) = expected_target {
                params["expectedTarget"] = target;
            }
            match app.session.execute("quickLauncher.setFavoriteShortcut", params) {
                Ok(_) => {
                    next_message = Some(if keys.is_empty() { tr("Shortcut cleared.").to_string() } else { tr("Shortcut saved.").to_string() });
                    app.ui.status = format!("{title} {}", tr("shortcut saved"));
                }
                Err(e) => next_message = Some(e.to_string()),
            }
        }
        Some(SettingsAction::RemoveFavorite { target, index }) => {
            if let Err(e) = app.session.execute("quickLauncher.favorite", json!({"target": target, "value": false})) {
                next_message = Some(e.to_string());
            } else if app.dialog_state.launcher.editing.as_ref().is_some_and(|d| d.target == ShortcutTarget::Favorite(index)) {
                app.dialog_state.launcher.editing = None;
            }
        }
        Some(SettingsAction::SetMaxResults(n)) => {
            if let Err(e) = app.session.execute("quickLauncher.setSettings", json!({"maxResults": n})) {
                next_message = Some(e.to_string());
            }
        }
        Some(SettingsAction::Close) => {
            close(app, ctx);
            return;
        }
    }
    app.dialog_state.launcher.message = next_message;
}
