//! UIKit's document picker with a delegate, for several files or a folder.

#![expect(clippy::useless_transmute, reason = "in the code of cidre's define_obj_type!, which can't be changed here")]

use std::cell::RefCell;
use std::path::PathBuf;

use cidre::{arc, define_obj_type, ns, objc, ui, ui::DocumentPickerDelegate, ut};
use effectcraft_ui_egui::DialogDone;

use super::{Pick, keep_file, keep_folder, scene};

/// The most files one import takes.
const MAX_FILES: usize = 64;

struct State {
    done: Option<DialogDone>,
    documents: PathBuf,
    folder: bool,
    ctx: egui::Context,
}

impl State {
    fn answer(&mut self, result: Result<Vec<String>, String>) {
        if let Some(done) = self.done.take() {
            done(result);
        }
        self.ctx.request_repaint();
    }
}

/// Read access to a picked folder, given back on drop.
struct Access(Vec<arc::R<ns::Url>>);

impl Drop for Access {
    fn drop(&mut self) {
        for url in &self.0 {
            url.stop_accessing_security_scoped_resource();
        }
    }
}

define_obj_type!(PickerDelegate + ui::DocumentPickerDelegateImpl, State, EFFECTCRAFT_PICKER_DELEGATE);

impl ui::DocumentPickerDelegate for PickerDelegate {}

#[objc::add_methods]
impl ui::DocumentPickerDelegateImpl for PickerDelegate {
    extern "C" fn impl_document_picker_did_pick_documents_at_urls(
        &mut self,
        _cmd: Option<&objc::Sel>,
        _picker: &mut ui::DocumentPickerViewController,
        urls: &ns::Array<ns::Url>,
    ) {
        picked(self.inner_mut(), urls);
    }

    extern "C" fn impl_document_picker_was_cancelled(&mut self, _cmd: Option<&objc::Sel>, _picker: &mut ui::DocumentPickerViewController) {
        self.inner_mut().answer(Ok(Vec::new()));
    }
}

thread_local! {
    /// The picker holds its delegate weakly.
    static DELEGATE: RefCell<Option<arc::R<PickerDelegate>>> = const { RefCell::new(None) };
}

/// Copies what was picked on a thread of its own: a movie can take a while.
fn picked(state: &mut State, urls: &ns::Array<ns::Url>) {
    if urls.len() > MAX_FILES {
        state.answer(Err(format!("Choose up to {MAX_FILES} files at a time.")));
        return;
    }
    let access = Access(urls.iter().filter(|url| state.folder && url.start_accessing_security_scoped_resource()).map(|url| url.retained()).collect());
    let paths: Option<Vec<PathBuf>> = urls.iter().map(|url| url.path().map(|p| PathBuf::from(p.to_string()))).collect();
    let (Some(paths), Some(done)) = (paths, state.done.take()) else {
        state.answer(Err("Files gave a place that is not a file. Download it in the Files app first.".into()));
        return;
    };
    let (documents, folder, ctx) = (state.documents.clone(), state.folder, state.ctx.clone());
    let copy = move || {
        let _access = access;
        let keep = if folder { keep_folder } else { keep_file };
        done(paths.iter().map(|path| keep(path, &documents).map(|kept| kept.to_string_lossy().into_owned())).collect());
        ctx.request_repaint();
    };
    // (a thread that can't start drops `done`; the shared interface then sees no answer)
    if let Err(e) = std::thread::Builder::new().name("ec-files-copy".into()).spawn(copy) {
        log::error!("cannot copy the picked files: {e}");
    }
}

pub fn show(pick: Pick, documents: PathBuf, done: DialogDone, ctx: &egui::Context) {
    let Some(mut front) = scene::front_controller() else {
        done(Err("The editor has no window to show Files in.".into()));
        return;
    };
    let mut types: Vec<arc::R<ut::Type>> = pick.exts.iter().filter_map(|ext| ut::Type::with_file_ext(&ns::String::with_str(ext))).collect();
    if types.is_empty() {
        types.push(if pick.folder { ut::Type::folder().retained() } else { ut::Type::item().retained() });
    }
    // Files are copied for the app by the picker; a folder can only be read in place.
    let mut picker = ui::DocumentPickerViewController::for_opening_content_types(&ns::Array::from_slice_retained(&types), !pick.folder);
    // Swiping a sheet away doesn't always reach the delegate; the full screen picker has Cancel.
    picker.set_modal_presentation_style(ui::ModalPresentationStyle::FullScreen);
    picker.set_allows_multiple_selection(pick.many);
    picker.set_should_show_file_extensions(true);
    if !pick.title.is_empty() {
        picker.set_title(Some(&ns::String::with_str(&pick.title)));
    }
    let delegate = PickerDelegate::with(State { done: Some(done), documents, folder: pick.folder, ctx: ctx.clone() });
    picker.set_delegate(Some(delegate.as_ref()));
    DELEGATE.with_borrow_mut(|kept| *kept = Some(delegate));
    front.present_vc(&picker, true);
}
