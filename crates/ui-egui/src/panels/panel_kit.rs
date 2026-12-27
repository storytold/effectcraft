//! Small immediate-mode controls shared by the Lumetri Scopes, Footage, Media Browser, Metadata,
//! Progress and Content-Aware Fill panels, each registering its automation id, and the line that
//! keeps the rows of a list apart.

use egui::{Align2, Rect, pos2, vec2};

use crate::theme::Tokens;
use crate::{EffectcraftApp, widgets};

/// A dropdown; returns the newly chosen index.
pub fn dropdown(app: &mut EffectcraftApp, ui: &mut egui::Ui, r: Rect, auto: &str, options: &[&str], cur: usize) -> Option<usize> {
    let t = app.tokens;
    let id = egui::Id::unique(("kit-dd", auto));
    let text = options.get(cur).copied().unwrap_or("");
    if widgets::dropdown(ui, r, text, &t, id).clicked() {
        widgets::open_popup(ui, id);
    }
    app.auto.add(auto, r, text);
    let opts: Vec<String> = options.iter().map(|s| s.to_string()).collect();
    widgets::popup_menu(ui, id, r.left_bottom(), &opts, Some(cur)).filter(|i| *i != cur)
}

/// A checkbox with a label; returns the new state.
pub fn checkbox(app: &mut EffectcraftApp, ui: &mut egui::Ui, at: egui::Pos2, auto: &str, text: &str, on: bool) -> bool {
    let t = app.tokens;
    let r = Rect::from_min_size(at, vec2(16.0, 16.0));
    let label = ui.painter().text(pos2(r.max.x + 6.0, r.center().y), Align2::LEFT_CENTER, text, Tokens::ui(12.0), t.text);
    let resp = widgets::checkbox_labelled(ui, r, label, on, &t, egui::Id::unique(("kit-cb", auto)));
    let clicked = resp.changed();
    widgets::checkbox_semantics(&resp, text, on != clicked);
    // The box and its label, both of which toggle it.
    app.auto.add(auto, resp.rect, text);
    if clicked { !on } else { on }
}

/// A text button; true when clicked.
pub fn button(app: &mut EffectcraftApp, ui: &mut egui::Ui, r: Rect, auto: &str, text: &str, primary: bool) -> bool {
    let t = app.tokens;
    let clicked = widgets::text_button(ui, r, text, primary, &t, egui::Id::unique(("kit-btn", auto))).clicked();
    app.auto.add(auto, r, text);
    clicked
}

/// A dimmed label at (x, y-row).
pub fn label(ui: &egui::Ui, at: egui::Pos2, text: &str, t: &Tokens) {
    ui.painter().text(pos2(at.x, at.y + 9.0), Align2::LEFT_CENTER, text, Tokens::ui(12.0), t.text_dim);
}

/// A draggable number; returns the new value.
#[allow(clippy::too_many_arguments)]
pub fn number(app: &mut EffectcraftApp, ui: &mut egui::Ui, at: egui::Pos2, auto: &str, v: f64, speed: f64, range: (f64, f64), dec: usize, suffix: &str) -> f64 {
    let t = app.tokens;
    let (r, nv, _) = widgets::hot_number_at(ui, at, egui::Id::unique(("kit-n", auto)), v, &widgets::HotSpec { speed, range, decimals: dec, suffix }, &t);
    app.auto.add(auto, r, &format!("{v}"));
    nv.unwrap_or(v)
}

/// Run a command, reporting errors in the status bar.
pub fn exec(app: &mut EffectcraftApp, id: &str, p: serde_json::Value) -> Option<serde_json::Value> {
    match app.session.execute(id, p) {
        Ok(v) => Some(v),
        Err(e) => {
            app.ui.status = e.to_string();
            None
        }
    }
}

/// Format seconds as `m:ss.ff`.
pub fn seconds(s: f64) -> String {
    let m = (s / 60.0).floor();
    format!("{}:{:05.2}", m as i64, s - m * 60.0)
}

/// A line just inside the lower edge (`bottom`) of a row, so the rows of a list read apart.
/// Decoration only: draw it after the row's background.
pub fn row_rule(p: &egui::Painter, x: egui::Rangef, bottom: f32, color: egui::Color32) {
    p.hline(x, bottom - 0.5, egui::Stroke::new(1.0, color));
}
