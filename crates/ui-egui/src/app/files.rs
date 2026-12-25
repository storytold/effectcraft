use super::{Dialog, EffectcraftApp};

impl EffectcraftApp {
    pub(crate) fn push_error_toast(&mut self, toast: crate::ErrorToast) {
        if self.error_toasts.len() >= crate::ErrorToast::MAX_PENDING {
            // Preserve the visible notification and summarize the pending backlog.
            let reports = self.error_toasts.drain(1..).fold(0usize, |sum, toast| sum.saturating_add(toast.reports));
            self.error_toasts.push_back(crate::ErrorToast::omitted(reports));
        }
        self.error_toasts.push_back(toast);
    }

    /// Taken before command `command` runs: where Back returns if the command is an import that shows files the
    /// project held already. The import itself selects the files it adds, so this is the Project panel as it was
    /// before it. `None` for a command that imports nothing.
    pub(crate) fn held_back_point(&self, command: &str) -> Option<crate::state::ProjectBack> {
        matches!(command, "file.import" | "file.importMultiple" | "file.importRecent" | "mediaBrowser.import").then(|| crate::panels::project::back_point(self))
    }

    /// Command `command` ran with `result`: show the files an import found in the project already, Back returning to
    /// `back` ([`Self::held_back_point`]), and report its errors ([`Self::report_import_errors`]).
    pub(crate) fn report_import(&mut self, command: &str, result: &serde_json::Value, back: Option<crate::state::ProjectBack>) {
        if let Some(back) = back {
            crate::panels::project::show_held(self, result, back);
        }
        self.report_import_errors(command, result);
    }

    /// The files of a pending `mediaBrowser.import` (`Browser::fetch`) are there: import them with its `params`, and
    /// show the ones the project held already as at once.
    pub fn import_fetched(&mut self, params: serde_json::Value) {
        const IMPORT: &str = "mediaBrowser.import";
        let back = self.held_back_point(IMPORT);
        match self.session.execute(IMPORT, params) {
            Ok(r) => {
                self.report_import(IMPORT, &r, back);
                if let Some(errs) = r["errors"].as_array().filter(|e| !e.is_empty()) {
                    self.ui.status = errs.iter().filter_map(|e| e.as_str()).collect::<Vec<_>>().join("; ");
                }
            }
            Err(e) => self.ui.status = e.to_string(),
        }
    }

    /// Imports can succeed as commands while individual files fail before a job starts.
    pub(crate) fn report_import_errors(&mut self, command: &str, result: &serde_json::Value) {
        if !matches!(command, "file.import" | "file.importMultiple" | "file.importRecent") {
            return;
        }
        let errors: Vec<&str> = result["errors"].as_array().into_iter().flatten().filter_map(serde_json::Value::as_str).collect();
        match errors.as_slice() {
            [] => {}
            [one] => self.ui.status = (*one).into(),
            [first, rest @ ..] => self.ui.status = format!("{first} (and {} more)", rest.len()),
        }
        if !errors.is_empty() {
            self.ui.status = crate::ErrorToast::bounded_text([self.ui.status.as_str()]);
            self.push_error_toast(crate::ErrorToast::new(errors.iter().copied(), Some(&self.ui.status)));
        }
    }

    /// Show the crash-recovery dialog for a previous run that didn't exit cleanly.
    pub fn offer_recovery(&mut self, r: effectcraft_engine::autosave::Recovery) {
        if r.autosave.is_some() {
            self.recovery = Some(r);
            self.dialog = Some(Dialog::Recovery);
        }
    }
}
