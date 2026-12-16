//! Preview for the settings dialogs that edit something that already exists (Solid Settings on a
//! solid layer, Camera Settings, Light Settings, Composition Settings, Mask Shape): After Effects' Preview
//! checkbox. Each change of the draft is applied to the project at once, so the canvas shows it
//! while it is made; OK keeps it and Cancel and Escape take it back.
//!
//! The preview is always the newest edit: each step first takes the last preview back and then
//! runs the dialog's command once with the draft's parameters, from a checkpoint taken just before
//! it. OK therefore leaves exactly one undo step, whatever was tried meanwhile, and Cancel only has
//! to put that checkpoint back. When the project changes underneath (a script, the control channel,
//! an Undo), the preview is taken out of it, keeping that change, and applied again on top. With
//! Preview off, or while the draft is refused, nothing is applied.
//!
//! While a preview is active the dialog opens at the lower right of the window, without the dark
//! backdrop, and the window behind it is not greyed out, so the canvas stays in view.

use egui::vec2;
use serde_json::Value;

use crate::panels::dialogs::Placement;
use crate::panels::layer_styles_dialog::{Checkpoint, checkpoint};
use crate::panels::preview_merge::{self, Applied};
use crate::{Dialog, EffectcraftApp};

/// Where a previewing dialog opens: the lower right, undimmed.
pub const PLACE: Placement = Placement { start: vec2(0.75, 0.8), dim: false };

/// The state of the one dialog being previewed (only one dialog is open at a time).
#[derive(Clone, Debug, Default)]
pub struct LivePreview {
    /// The dialog this belongs to; a preview left over from another one is ignored.
    dialog: Option<Dialog>,
    /// The Preview checkbox.
    pub on: bool,
    /// The draft's parameters when the dialog opened: nothing is applied while it equals them.
    baseline: Option<Value>,
    shown: Option<Shown>,
}

/// A preview that is in the project: what ran, the project and history just before it, and the
/// project right after it.
#[derive(Clone, Debug)]
struct Shown {
    command: String,
    params: Value,
    before: Checkpoint,
    after: Applied,
}

impl LivePreview {
    fn active_for(&self, dialog: Option<Dialog>) -> bool {
        self.dialog.is_some() && self.dialog == dialog
    }
}

/// Start previewing for `dialog`, which has just opened on an existing item (Preview on).
pub fn begin(app: &mut EffectcraftApp, dialog: Dialog) {
    app.dialog_state.live = LivePreview { dialog: Some(dialog), on: true, ..Default::default() };
}

/// The dialog that is open is previewing.
pub fn active(app: &EffectcraftApp) -> bool {
    app.dialog_state.live.active_for(app.dialog)
}

/// Where the open dialog goes: the lower right, undimmed, while it previews; else the middle.
pub fn place(app: &EffectcraftApp) -> Placement {
    if active(app) { PLACE } else { Placement::default() }
}

/// Keep the project in step with the draft: `command` with `params` is what OK would run. The
/// first call (the draft as it opened) only notes it.
pub fn sync(app: &mut EffectcraftApp, command: &str, params: Value) {
    if !active(app) {
        return;
    }
    let live = &app.dialog_state.live;
    if live.baseline.is_none() {
        app.dialog_state.live.baseline = Some(params);
        return;
    }
    let want = live.on && live.baseline.as_ref() != Some(&params);
    let current = live.shown.as_ref().is_some_and(|s| s.command == command && s.params == params && s.after.is_current(app));
    if want && current {
        return;
    }
    put_back(app);
    if want {
        show(app, command, params);
    }
}

/// The draft cannot be applied as it stands: take back what the preview shows.
pub fn withdraw(app: &mut EffectcraftApp) {
    if active(app) {
        put_back(app);
    }
}

fn show(app: &mut EffectcraftApp, command: &str, params: Value) {
    let before = checkpoint(app);
    match app.session.execute(command, params.clone()) {
        Ok(_) => {
            let after = preview_merge::applied(app);
            app.dialog_state.live.shown = Some(Shown { command: command.to_string(), params, before, after });
        }
        Err(e) => app.ui.status = e.to_string(),
    }
}

/// The project without the preview, keeping every other edit.
fn put_back(app: &mut EffectcraftApp) {
    if let Some(shown) = app.dialog_state.live.shown.take() {
        preview_merge::rollback(app, shown.before, Some(&shown.after));
    }
}

/// OK: the preview's result is the edit. The preview is first brought up to `command` with
/// `params`, the draft as OK found it (an edit made in the same frame as OK is not in the last
/// preview). Returns whether the project then already has the edit (the caller must not run the
/// command again); otherwise the caller runs it, as without a preview.
pub fn keep(app: &mut EffectcraftApp, command: &str, params: Value) -> bool {
    sync(app, command, params);
    let kept = active(app) && app.dialog_state.live.shown.is_some();
    app.dialog_state.live = LivePreview::default();
    kept
}

/// Cancel and Escape: take back whatever the preview applied.
pub fn cancel(app: &mut EffectcraftApp) {
    withdraw(app);
    app.dialog_state.live = LivePreview::default();
}

/// The Preview checkbox, when the open dialog previews; `id` is its automation id.
pub fn checkbox(ui: &mut egui::Ui, auto: &mut crate::automation::Registry, on: &mut bool, id: &str) {
    let r = ui.checkbox(on, crate::i18n::tr("Preview"));
    auto.add(id, r.rect, "Preview");
}
