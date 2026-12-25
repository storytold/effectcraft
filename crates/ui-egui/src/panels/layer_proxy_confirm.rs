//! Confirmation dialogs for the Timeline's per-layer Auto Proxy button (right of Lock).
//!
//! Starting a layer proxy asks to confirm (100% resolution, ProRes 4444 RGBA transparent format,
//! layer visible span). Removing/cancelling an existing or running proxy also asks to confirm so
//! a stray click never forces an accidental re-render.
//!
//! Automation ids: `dialog.layerProxy.confirm`, `dialog.layerProxy.cancel`.

use effectcraft_engine::project::{ItemId, LayerId};
use egui::{Color32, vec2};
use serde_json::json;

use crate::i18n::tr;
use crate::theme::Tokens;
use crate::{Dialog, EffectcraftApp};

#[derive(Clone, Debug, Default)]
pub struct Pending {
    pub comp: Option<ItemId>,
    pub layer: Option<LayerId>,
    pub layer_name: String,
    pub cancel: bool,
    pub running: bool,
    pub output_path: String,
    pub duration_s: f64,
}

/// Open the confirmation dialog to start rendering a transparent 100% proxy for `layer_id`.
pub fn open_start(app: &mut EffectcraftApp, comp_id: ItemId, layer_id: LayerId) {
    let Some(comp) = app.session.project.comp(comp_id) else { return };
    let Some(layer) = comp.layer(layer_id) else { return };
    let start = layer.in_point.max(effectcraft_engine::time::Tick::ZERO);
    let end = layer.out_point.min(comp.duration);
    let duration_s = (end - start).seconds().max(0.0);
    let output_path = app.session.layer_proxy_output_path(comp_id, layer_id).unwrap_or_default();
    app.dialog_state.layer_proxy =
        Pending { comp: Some(comp_id), layer: Some(layer_id), layer_name: layer.name.clone(), cancel: false, running: false, output_path, duration_s };
    app.dialog = Some(Dialog::LayerProxyConfirm);
}

/// Open the confirmation dialog to cancel/remove an active or running proxy for `layer_id`.
pub fn open_cancel(app: &mut EffectcraftApp, comp_id: ItemId, layer_id: LayerId) {
    let Some(comp) = app.session.project.comp(comp_id) else { return };
    let Some(layer) = comp.layer(layer_id) else { return };
    let running = app.session.layer_proxy_running(comp_id, layer_id);
    let output_path = layer
        .proxy
        .as_ref()
        .map(|p| p.footage.path.clone())
        .or_else(|| app.session.layer_proxy_job.as_ref().filter(|j| j.comp == comp_id && j.layer == layer_id).map(|j| j.output_path.clone()))
        .unwrap_or_default();
    app.dialog_state.layer_proxy =
        Pending { comp: Some(comp_id), layer: Some(layer_id), layer_name: layer.name.clone(), cancel: true, running, output_path, duration_s: 0.0 };
    app.dialog = Some(Dialog::LayerProxyConfirm);
}

pub fn show(app: &mut EffectcraftApp, ctx: &egui::Context, t: &Tokens) {
    let pending = app.dialog_state.layer_proxy.clone();
    let (Some(comp_id), Some(layer_id)) = (pending.comp, pending.layer) else {
        app.dialog = None;
        return;
    };
    let title = if pending.cancel { "Cancel Layer Proxy" } else { "Start Layer Proxy" };
    let busy = !pending.cancel && app.session.any_layer_proxy_running();
    let mut answer: Option<bool> = None;
    super::dialogs::modal(ctx, title, vec2(480.0, 196.0), t, |ui| {
        if pending.cancel {
            let heading = if pending.running {
                format!("Stop proxy render for \"{}\"?", pending.layer_name)
            } else {
                format!("Remove proxy for \"{}\"?", pending.layer_name)
            };
            ui.add(egui::Label::new(egui::RichText::new(heading).color(t.tab_text_active)).wrap());
            ui.add_space(6.0);
            ui.add(
                egui::Label::new(
                    egui::RichText::new(tr("The layer will return to live rendering. Turning Auto Proxy back on will require re-rendering."))
                        .color(t.text_dim)
                        .size(11.0),
                )
                .wrap(),
            );
            if !pending.output_path.is_empty() {
                ui.add_space(4.0);
                ui.add(egui::Label::new(egui::RichText::new(&pending.output_path).color(t.text_dim).size(10.5)).wrap());
            }
            ui.add_space(18.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let btn_label = if pending.running { "  Stop Render  " } else { "  Remove Proxy  " };
                let r = ui.add(egui::Button::new(egui::RichText::new(tr(btn_label)).color(Color32::WHITE)).fill(t.danger));
                app.auto.add("dialog.layerProxy.confirm", r.rect, if pending.running { "Stop Render" } else { "Remove Proxy" });
                if r.clicked() {
                    answer = Some(true);
                }
                let r = ui.button(tr("Keep Proxy"));
                app.auto.add("dialog.layerProxy.cancel", r.rect, "Keep Proxy");
                if r.clicked() {
                    answer = Some(false);
                }
            });
        } else {
            let heading = format!("Render transparent proxy for \"{}\"?", pending.layer_name);
            ui.add(egui::Label::new(egui::RichText::new(heading).color(t.tab_text_active)).wrap());
            ui.add_space(6.0);
            let spec = format!("100% resolution · ProRes 4444 (RGBA) · {:.2}s", pending.duration_s);
            ui.label(egui::RichText::new(spec).color(t.text_dim).size(11.5));
            if busy {
                ui.add_space(4.0);
                ui.label(egui::RichText::new(tr("Another layer proxy render is already running.")).color(t.danger).size(11.0));
            }
            if !pending.output_path.is_empty() {
                ui.add_space(4.0);
                ui.add(egui::Label::new(egui::RichText::new(&pending.output_path).color(t.text_dim).size(10.5)).wrap());
            }
            ui.add_space(18.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let r = ui.add_enabled(!busy, egui::Button::new(egui::RichText::new(tr("  Start Proxy  ")).color(Color32::WHITE)).fill(t.accent));
                app.auto.add("dialog.layerProxy.confirm", r.rect, "Start Proxy");
                if r.clicked() {
                    answer = Some(true);
                }
                let r = ui.button(tr("Cancel"));
                app.auto.add("dialog.layerProxy.cancel", r.rect, "Cancel");
                if r.clicked() {
                    answer = Some(false);
                }
            });
        }
    });
    if answer.is_none() && ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        answer = Some(false);
    }
    if answer.is_none() && !pending.cancel && !busy && ctx.input(|i| i.key_pressed(egui::Key::Enter)) {
        answer = Some(true);
    }
    let Some(confirmed) = answer else { return };
    app.dialog = None;
    app.dialog_state.layer_proxy = Pending::default();
    if confirmed {
        if pending.cancel {
            let _ = crate::menus::run_engine(app, ctx, "layer.clearProxy", json!({"comp": comp_id.0, "layer": layer_id.0}));
        } else {
            let _ = crate::menus::run_engine(app, ctx, "layer.autoProxy", json!({"comp": comp_id.0, "layer": layer_id.0}));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use effectcraft_engine::project::{Footage, FootageKind, LayerId, LayerProxy};
    use effectcraft_engine::time::Tick;

    #[test]
    fn cancel_dialog_ignores_enter_and_closes_on_escape() {
        let ctx = egui::Context::default();
        let mut s = effectcraft_engine::Session::default();
        s.execute("comp.new", json!({"name": "C", "width": 16, "height": 16, "frameRate": 10, "duration": 2})).unwrap();
        let cid = s.active_comp_id().unwrap();
        let r = s.execute("layer.newSolid", json!({"name": "Solid 1"})).unwrap();
        let lid = LayerId(r["layer"].as_u64().unwrap());
        std::sync::Arc::make_mut(&mut s.project).comp_mut(cid).unwrap().layer_mut(lid).unwrap().proxy = Some(Box::new(LayerProxy {
            footage: Footage { path: "/tmp/p.mov".into(), kind: FootageKind::Video, width: 16, height: 16, has_video: true, ..Default::default() },
            in_point: Tick::ZERO,
            out_point: Tick::from_seconds_f64(2.0),
            enabled: true,
        }));
        let mut app = EffectcraftApp::new(s);
        crate::theme::install(&ctx, &app.tokens, crate::i18n::language(&app));

        open_cancel(&mut app, cid, lid);
        assert_eq!(app.dialog, Some(Dialog::LayerProxyConfirm));
        assert!(app.dialog_state.layer_proxy.cancel);

        // Pressing Enter on the remove confirmation dialog must NOT remove the proxy.
        crate::panels::dialogs::press_key(&mut app, &ctx, egui::Key::Enter, egui::Modifiers::NONE);
        assert_eq!(app.dialog, Some(Dialog::LayerProxyConfirm));
        assert!(app.session.project.comp(cid).unwrap().layer(lid).unwrap().proxy.is_some());

        // Pressing Escape dismisses the dialog and keeps the proxy.
        crate::panels::dialogs::press_key(&mut app, &ctx, egui::Key::Escape, egui::Modifiers::NONE);
        assert!(app.dialog.is_none());
        assert!(app.session.project.comp(cid).unwrap().layer(lid).unwrap().proxy.is_some());
    }
}
