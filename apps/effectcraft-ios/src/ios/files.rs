//! The Files pickers behind the shared interface's file dialogs.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, PoisonError};

use effectcraft_engine::Session;
use effectcraft_ui_egui::{FileDialog, Hooks};

use super::scene;
use crate::files::{Exports, keep_file, keep_folder};

mod picker;

/// What a picker is for.
struct Pick {
    title: String,
    /// File extensions to offer; none: every file.
    exts: Vec<String>,
    many: bool,
    folder: bool,
}

pub struct Files {
    documents: PathBuf,
    ctx: egui::Context,
    exports: Arc<Mutex<Exports>>,
    messages: (Sender<String>, Receiver<String>),
}

impl Files {
    pub fn new(documents: PathBuf, ctx: &egui::Context) -> Files {
        Files { documents, ctx: ctx.clone(), exports: Arc::default(), messages: channel() }
    }

    pub fn install(&self, hooks: &mut Hooks) {
        let (documents, exports, ctx) = (self.documents.clone(), self.exports.clone(), self.ctx.clone());
        hooks.file_dialog_async = Some(Box::new(move |dialog, done| {
            match request(dialog) {
                Ok(pick) => picker::show(pick, documents.clone(), done, &ctx),
                Err(suggested) => {
                    let staged = exports.lock().unwrap_or_else(PoisonError::into_inner).stage(&documents, &suggested);
                    done(staged.map(|path| vec![path.to_string_lossy().into_owned()]));
                }
            }
            ctx.request_repaint();
        }));
        let (exports, ctx) = (self.exports.clone(), self.ctx.clone());
        hooks.file_dialog_written = Some(Box::new(move |path, result| {
            exports.lock().unwrap_or_else(PoisonError::into_inner).finished(Path::new(path), result.is_ok());
            ctx.request_repaint();
        }));
    }

    /// What to tell the user about finished exports.
    pub fn message(&self) -> Option<String> {
        self.messages.1.try_recv().ok()
    }

    /// Offers the next finished save to Files once nothing covers the editor.
    pub fn export_next(&self, session: &mut Session) {
        if scene::covered() || session.is_rendering() {
            return;
        }
        let Some(path) = self.exports.lock().unwrap_or_else(PoisonError::into_inner).take_ready() else { return };
        let (tell, ctx, kept) = (self.messages.0.clone(), self.ctx.clone(), path.clone());
        // Streams the file through UIKit.
        let shown = robius_file_picker::FileDialog::new().save_to_downloads(&path, move |result| {
            let message = match result {
                Ok(Some(_)) => "Saved to Files".to_owned(),
                Ok(None) => format!("Not saved to Files. The app keeps its copy: {}", in_documents(&kept)),
                Err(e) => format!("Could not save to Files ({e}). The app keeps its copy: {}", in_documents(&kept)),
            };
            let _ = tell.send(message);
            ctx.request_repaint();
        });
        if let Err(e) = shown {
            let _ = self.messages.0.send(format!("Could not open Files ({e}). The app keeps its copy: {}", in_documents(&path)));
        }
    }
}

/// `path` as the Files app shows it, from the app's folder on.
fn in_documents(path: &Path) -> String {
    path.iter().skip_while(|part| *part != "Documents").skip(1).collect::<PathBuf>().display().to_string()
}

/// The picker for `dialog`, or the name to save as.
fn request(dialog: FileDialog) -> Result<Pick, String> {
    let open = |title: &str, exts, many| Ok(Pick { title: title.to_owned(), exts, many, folder: false });
    let folder = |title: String| Ok(Pick { title, exts: Vec::new(), many: false, folder: true });
    match dialog {
        FileDialog::Open { exts, many } => open("Import", exts, many),
        FileDialog::OpenProject => open("Open Project", vec!["ecproj".into(), "ecprojx".into()], false),
        FileDialog::Script { exts, any, many, prompt, .. } => open(&prompt, if any { Vec::new() } else { exts }, many),
        FileDialog::Folder => folder(String::new()),
        FileDialog::ScriptFolder { prompt, .. } => folder(prompt),
        FileDialog::Save { default, .. } | FileDialog::ScriptSave { default, .. } => Err(default),
    }
}
