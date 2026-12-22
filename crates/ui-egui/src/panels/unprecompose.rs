//! Layer ▸ Un-precompose from the menu: when expanding a selected pre-comp layer would change the
//! picture or drop something (the command's dry run lists why), the reasons are shown first and the
//! user chooses to cancel or to unpack anyway (`force`), once for all selected layers. Cancel
//! changes nothing; pre-comp layers without reasons are unpacked at once. Selected layers that
//! cannot be unpacked at all (locked, not a pre-comp) are left alone and named in the status line;
//! with nothing else selected that is the command's error, without the prompt. Agents running `layer.unprecompose` with
//! `engine.execute` are never asked: they pass `force` or get the error listing the reasons.
//!
//! Automation ids: `dialog.unprecompose.force`, `dialog.unprecompose.cancel`.

use crate::i18n::tr;
use egui::vec2;
use serde_json::{Value, json};

use crate::theme::Tokens;
use crate::{Dialog, EffectcraftApp};

const COMMAND: &str = "layer.unprecompose";

/// The unpack waiting on the prompt: its params and the dry run's reasons.
#[derive(Clone, Debug, Default)]
pub struct Pending {
    pub command: Option<(Value, Vec<String>)>,
    /// The project the reasons are about (`Session::revision`, `History::moves`): when it has changed
    /// by the time of the answer, they are worked out again.
    state: (u64, u64),
    /// Whether it unpacks more than one pre-comp layer.
    pub several: bool,
}

/// Whether command `id` with `params` needs the prompt first. When it does, the prompt opens
/// holding the command and the caller must not run it. `Err` when the dry run fails (a locked
/// layer, a layer that is not a pre-comp, and no other), with the message.
pub fn guard(app: &mut EffectcraftApp, id: &str, params: &Value) -> Result<bool, String> {
    if id != COMMAND || params.get("force") == Some(&Value::Bool(true)) || params.get("dryRun") == Some(&Value::Bool(true)) {
        return Ok(false);
    }
    let mut dry = params.as_object().cloned().unwrap_or_default();
    dry.insert("dryRun".into(), Value::Bool(true));
    let r = app.session.execute(COMMAND, Value::Object(dry)).map_err(|e| e.to_string())?;
    let warnings = texts(&r["warnings"]);
    if warnings.is_empty() {
        return Ok(false);
    }
    // Only the layers the warnings are about, whatever is selected or unlocked by the time the
    // prompt is answered. The others are named now.
    report_skipped(app, id, &r);
    let mut pinned = params.as_object().cloned().unwrap_or_default();
    pinned.remove("layer");
    // (`"@id"`: a layer deleted meanwhile is an error, never another one in its place.)
    let ids = r["precomps"].as_array().into_iter().flatten().map(|id| json!(format!("@{id}")));
    pinned.insert("layers".into(), ids.collect());
    if let Some(comp) = app.session.active_comp_id().filter(|_| !pinned.contains_key("comp")) {
        pinned.insert("comp".into(), json!(comp.0));
    }
    let several = r["precomps"].as_array().is_some_and(|l| l.len() > 1);
    let state = (app.session.revision, app.session.history.moves);
    app.dialog_state.unprecompose = Pending { command: Some((Value::Object(pinned), warnings)), state, several };
    app.dialog = Some(Dialog::Unprecompose);
    Ok(true)
}

/// Name the selected layers the command left alone in the status line, from its `result`.
pub(crate) fn report_skipped(app: &mut EffectcraftApp, id: &str, result: &Value) {
    let skipped = texts(&result["skipped"]);
    if id == COMMAND && !skipped.is_empty() {
        app.ui.status = skipped.join("; ");
    }
}

fn texts(v: &Value) -> Vec<String> {
    v.as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect()
}

pub fn show(app: &mut EffectcraftApp, ctx: &egui::Context, t: &Tokens) {
    let Some((_, warnings)) = app.dialog_state.unprecompose.command.clone() else {
        app.dialog = None;
        return;
    };
    let (heading, dropped) = if app.dialog_state.unprecompose.several {
        (
            tr("Unpacking these pre-comp layers changes the picture or drops something:"),
            tr("What the pre-comp layers themselves carry is dropped. You can undo this."),
        )
    } else {
        (
            tr("Unpacking this pre-comp layer changes the picture or drops something:"),
            tr("What the pre-comp layer itself carries is dropped. You can undo this."),
        )
    };
    let mut answer: Option<bool> = None;
    super::dialogs::modal_vertical(ctx, "Un-precompose", vec2(520.0, 300.0), t, |ui| {
        ui.label(egui::RichText::new(heading).color(t.tab_text_active));
        ui.add_space(6.0);
        egui::ScrollArea::vertical().max_height(160.0).show(ui, |ui| {
            for w in &warnings {
                ui.label(egui::RichText::new(format!("•  {w}")).color(t.tab_text_active));
            }
        });
        ui.add_space(4.0);
        ui.label(egui::RichText::new(dropped).color(t.text_dim).size(11.0));
        ui.add_space(14.0);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let label = tr("Unpack Anyway");
            let r = ui.button(label);
            app.auto.add("dialog.unprecompose.force", r.rect, label);
            if r.clicked() {
                answer = Some(true);
            }
            let r = ui.button(tr("Cancel"));
            app.auto.add("dialog.unprecompose.cancel", r.rect, "Cancel");
            if r.clicked() {
                answer = Some(false);
            }
        });
    });
    if answer.is_none() && ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        answer = Some(false);
    }
    if let Some(go) = answer {
        finish(app, ctx, go);
    }
}

/// The prompt's answer: Cancel (`false`) drops the unpack, Unpack Anyway runs it with `force`.
fn finish(app: &mut EffectcraftApp, ctx: &egui::Context, go: bool) {
    app.dialog = None;
    let (revision, moves) = app.dialog_state.unprecompose.state;
    let Some((params, _)) = app.dialog_state.unprecompose.command.take() else { return };
    if go {
        // After an undo, other layers can have the ids of the ones that were asked about.
        if app.session.history.moves != moves {
            app.ui.status = tr("The project was undone meanwhile, so nothing was unpacked").to_string();
            return;
        }
        // The answer is about the project as it was. After an edit the prompt opens again with the
        // reasons there are now.
        if app.session.revision != revision && guard(app, COMMAND, &params) == Ok(true) {
            return;
        }
        // An error is already in the status bar.
        let _ = crate::menus::run_engine(app, ctx, COMMAND, forced(&params));
    }
}

/// `params` with the user's consent to the reasons the prompt listed.
fn forced(params: &Value) -> Value {
    let mut p = params.as_object().cloned().unwrap_or_default();
    p.insert("force".into(), json!(true));
    Value::Object(p)
}

#[cfg(test)]
mod tests {
    use super::*;
    use effectcraft_engine::Session;

    /// A comp with two solids nested into a pre-comp; the pre-comp layer's id.
    fn scene(app: &mut EffectcraftApp) -> u64 {
        let s = &mut app.session;
        s.execute("comp.new", json!({"name": "Main", "width": 640, "height": 360, "duration": 4.0, "fps": 24.0})).unwrap();
        let a = s.execute("layer.newSolid", json!({"color": "#ff0000"})).unwrap()["layer"].as_u64().unwrap();
        let b = s.execute("layer.newSolid", json!({"color": "#00ff00"})).unwrap()["layer"].as_u64().unwrap();
        s.execute("layer.precompose", json!({"layers": [a, b], "name": "Inner"})).unwrap()["layer"].as_u64().unwrap()
    }

    fn layer_count(s: &Session) -> usize {
        s.active_comp().map_or(0, |c| c.layers.len())
    }

    fn fresh() -> (egui::Context, EffectcraftApp) {
        let ctx = egui::Context::default();
        let app = EffectcraftApp::new(Session::default());
        crate::theme::install(&ctx, &app.tokens, crate::i18n::language(&app));
        (ctx, app)
    }

    #[test]
    fn the_menu_asks_and_unpack_anyway_unpacks() {
        let (ctx, mut app) = fresh();
        let pre = scene(&mut app);
        app.session.execute("prop.set", json!({"layer": pre, "path": "transform/opacity", "value": 50})).unwrap();
        let params = json!({"layers": [pre]});
        let r = crate::menus::invoke(&mut app, &ctx, COMMAND, params.clone()).unwrap();
        assert_eq!(r, json!({"dialog": "unprecompose"}));
        assert_eq!(app.dialog, Some(Dialog::Unprecompose));
        let (_, warnings) = app.dialog_state.unprecompose.command.clone().unwrap();
        assert!(warnings.iter().any(|w| w.contains("Opacity")), "{warnings:?}");
        // Drawn, the prompt offers both answers under their automation ids.
        crate::panels::dialogs::press_key(&mut app, &ctx, egui::Key::A, egui::Modifiers::NONE);
        assert!(app.auto.find("dialog.unprecompose.force").is_some() && app.auto.find("dialog.unprecompose.cancel").is_some());
        // Escape is Cancel: nothing changes.
        crate::panels::dialogs::press_key(&mut app, &ctx, egui::Key::Escape, egui::Modifiers::NONE);
        assert!(app.dialog.is_none() && app.dialog_state.unprecompose.command.is_none());
        assert_eq!(layer_count(&app.session), 1, "Cancel left the pre-comp layer");
        // Unpack Anyway unpacks.
        crate::menus::invoke(&mut app, &ctx, COMMAND, params).unwrap();
        assert_eq!(app.dialog, Some(Dialog::Unprecompose));
        finish(&mut app, &ctx, true);
        assert!(app.dialog.is_none());
        assert_eq!(layer_count(&app.session), 2, "the two solids are back");
    }

    #[test]
    fn a_clean_precomp_unpacks_without_asking_and_a_locked_one_is_an_error() {
        let (ctx, mut app) = fresh();
        let pre = scene(&mut app);
        assert_eq!(guard(&mut app, COMMAND, &json!({"layers": [pre]})), Ok(false));
        crate::menus::invoke(&mut app, &ctx, COMMAND, json!({"layers": [pre]})).unwrap();
        assert!(app.dialog.is_none());
        assert_eq!(layer_count(&app.session), 2);

        let (_, mut app) = fresh();
        let pre = scene(&mut app);
        app.session.execute("prop.set", json!({"layer": pre, "path": "transform/opacity", "value": 50})).unwrap();
        app.session.execute("layer.setSwitch", json!({"layers": [pre], "switch": "lock", "value": true})).unwrap();
        let e = guard(&mut app, COMMAND, &json!({"layers": [pre]})).unwrap_err();
        assert!(e.contains("locked"), "{e}");
        assert!(app.dialog.is_none());
        assert_eq!(layer_count(&app.session), 1);
        // Consented and dry-run calls, and other commands, are not asked.
        assert_eq!(guard(&mut app, COMMAND, &json!({"layers": [pre], "force": true})), Ok(false));
        assert_eq!(guard(&mut app, COMMAND, &json!({"layers": [pre], "dryRun": true})), Ok(false));
        assert_eq!(guard(&mut app, "layer.precompose", &json!({})), Ok(false));
    }

    /// Several selected pre-comp layers (#3519): one question for all, whose reasons name their
    /// layers, and a selected layer that is no pre-comp is named in the status line.
    #[test]
    fn several_precomp_layers_are_asked_about_once_and_others_are_named() {
        let (ctx, mut app) = fresh();
        let one = scene(&mut app);
        app.session.execute("edit.duplicate", json!({"layers": [one]})).unwrap();
        let two = app.session.state.selected_layers[0].0;
        let plain = app.session.execute("layer.newSolid", json!({"color": "#0000ff", "name": "Plain"})).unwrap()["layer"].as_u64().unwrap();
        app.session.execute("prop.set", json!({"layer": two, "path": "transform/opacity", "value": 50})).unwrap();
        app.session.execute("layer.select", json!({"layers": [one, two, plain]})).unwrap();
        let r = crate::menus::invoke(&mut app, &ctx, COMMAND, json!({})).unwrap();
        assert_eq!(r, json!({"dialog": "unprecompose"}));
        assert!(app.dialog_state.unprecompose.several);
        let (_, warnings) = app.dialog_state.unprecompose.command.clone().unwrap();
        assert!(warnings.len() == 1 && warnings[0].starts_with('“') && warnings[0].contains("Opacity"), "{warnings:?}");
        assert_eq!(app.ui.status, "“Plain” is not a pre-comp layer");
        finish(&mut app, &ctx, true);
        assert_eq!(layer_count(&app.session), 5, "two solids each, and Plain");
    }

    /// The answer covers the layers the prompt listed: one that was locked then and is unlocked
    /// before the answer is not unpacked.
    #[test]
    fn a_layer_unlocked_while_the_prompt_is_open_is_left_alone() {
        let (ctx, mut app) = fresh();
        let one = scene(&mut app);
        app.session.execute("edit.duplicate", json!({"layers": [one]})).unwrap();
        let two = app.session.state.selected_layers[0].0;
        app.session.execute("prop.set", json!({"layer": one, "path": "transform/opacity", "value": 50})).unwrap();
        app.session.execute("layer.setSwitch", json!({"layers": [two], "switch": "lock", "value": true})).unwrap();
        crate::menus::invoke(&mut app, &ctx, COMMAND, json!({"layers": [one, two]})).unwrap();
        assert!(app.ui.status.contains("locked"), "{}", app.ui.status);
        app.session.execute("layer.setSwitch", json!({"layers": [two], "switch": "lock", "value": false})).unwrap();
        finish(&mut app, &ctx, true);
        assert_eq!((app.dialog, layer_count(&app.session)), (Some(Dialog::Unprecompose), 2), "the project changed: asked again");
        finish(&mut app, &ctx, true);
        assert_eq!(layer_count(&app.session), 3, "two solids and the other pre-comp layer");
    }

    /// The answer covers the project the prompt was about: after an edit it asks again, with a
    /// reason that came up. A listed layer that is deleted meanwhile is an error, not another layer.
    #[test]
    fn a_reason_that_comes_up_while_the_prompt_is_open_is_asked_about() {
        let (ctx, mut app) = fresh();
        let one = scene(&mut app);
        app.session.execute("edit.duplicate", json!({"layers": [one]})).unwrap();
        let two = app.session.state.selected_layers[0].0;
        let opacity =
            |app: &mut EffectcraftApp, l: u64| app.session.execute("prop.set", json!({"layer": l, "path": "transform/opacity", "value": 50})).unwrap();
        opacity(&mut app, one);
        crate::menus::invoke(&mut app, &ctx, COMMAND, json!({"layers": [one, two]})).unwrap();
        opacity(&mut app, two);
        finish(&mut app, &ctx, true);
        assert_eq!((app.dialog, layer_count(&app.session)), (Some(Dialog::Unprecompose), 2), "asked again, nothing changed");
        assert_eq!(app.dialog_state.unprecompose.command.as_ref().unwrap().1.len(), 2);
        app.session.execute("edit.clear", json!({"layers": [two]})).unwrap();
        finish(&mut app, &ctx, true);
        assert!(app.dialog.is_none() && app.ui.status.contains("no layer"), "{}", app.ui.status);
        assert_eq!(layer_count(&app.session), 1);
    }

    /// Once the layer that was asked about is undone, another pre-comp layer can have its id: the
    /// answer is not about that one.
    #[test]
    fn an_answer_about_an_undone_layer_unpacks_nothing() {
        let (ctx, mut app) = fresh();
        let pre = scene(&mut app);
        let other = |app: &mut EffectcraftApp| {
            app.session.execute("edit.duplicate", json!({"layers": [pre]})).unwrap();
            app.session.state.selected_layers[0].0
        };
        let asked = other(&mut app);
        let fade = |app: &mut EffectcraftApp, opacity: f64| {
            app.session.execute("prop.set", json!({"layer": asked, "path": "transform/opacity", "value": opacity, "merge": "fade"})).unwrap();
        };
        fade(&mut app, 50.0);
        crate::menus::invoke(&mut app, &ctx, COMMAND, json!({"layers": [asked]})).unwrap();
        assert_eq!(app.dialog, Some(Dialog::Unprecompose));
        // Folded into the step before, so the history has no state left that the prompt was about.
        fade(&mut app, 60.0);
        assert!(app.session.undo() && app.session.undo());
        assert_eq!(other(&mut app), asked, "a new layer with the same id");
        finish(&mut app, &ctx, true);
        assert_eq!((app.dialog, layer_count(&app.session)), (None, 2), "{}", app.ui.status);
        assert!(app.ui.status.contains("nothing was unpacked"), "{}", app.ui.status);
    }

    /// Also after a change that is no undo step (a tracker's result, a comp's Resolution).
    #[test]
    fn a_change_that_is_no_undo_step_asks_again() {
        let (ctx, mut app) = fresh();
        let pre = scene(&mut app);
        app.session.execute("prop.set", json!({"layer": pre, "path": "transform/opacity", "value": 50})).unwrap();
        crate::menus::invoke(&mut app, &ctx, COMMAND, json!({"layers": [pre]})).unwrap();
        let comp = app.session.active_comp_id().unwrap();
        app.session.set_resolution(comp, effectcraft_engine::project::Resolution::Half).unwrap();
        finish(&mut app, &ctx, true);
        assert_eq!((app.dialog, layer_count(&app.session)), (Some(Dialog::Unprecompose), 1), "asked again");
        finish(&mut app, &ctx, true);
        assert_eq!((app.dialog, layer_count(&app.session)), (None, 2), "{}", app.ui.status);
    }
}
