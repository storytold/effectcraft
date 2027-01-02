//! The open project's footage, as work that can outlive the project reads it.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use effectcraft_project::{Footage, Item};
use effectcraft_raster::AuxChannels;
use effectcraft_raster::channels3d::AuxNeed;
use effectcraft_render::disk_cache::{DiskCache, Frame8};
use effectcraft_render::reads::ReadLog;
use effectcraft_render::{FloatCurve, FootageSource, LocalizeConfig, LocalizeReport, RenderRead};

use super::render::forget_files;
use super::{Arc, Image, ItemId, Session, Tick};

impl Session {
    /// The session's footage for work off the UI thread, which can still run when the project
    /// closes. From then on ([`Session::replace_project`]) it reads nothing and answers that it is
    /// called off, so no render made from it is kept, and a file whose read was under way is
    /// forgotten when that read ends. Closing the project waits for none of this.
    pub fn footage_while_open(&self) -> Arc<dyn FootageSource> {
        Arc::new(WhileOpen { source: self.footage.clone(), closed: self.project_closed.clone() })
    }
}

/// See [`Session::footage_while_open`].
struct WhileOpen {
    source: Arc<dyn FootageSource>,
    closed: Arc<AtomicBool>,
}

impl WhileOpen {
    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    /// What `f` reads of `footage`'s files.
    fn read<R>(&self, footage: &Footage, f: impl FnOnce() -> Option<R>) -> Option<R> {
        if self.is_closed() {
            return None;
        }
        let out = f();
        if self.is_closed() {
            // (Close has let go of the project's files, perhaps before this read opened one)
            forget_files(self.source.as_ref(), footage);
        }
        out
    }
}

impl FootageSource for WhileOpen {
    fn frame(&self, item: ItemId, footage: &Footage, t: Tick) -> Option<Arc<Image>> {
        self.read(footage, || self.source.frame(item, footage, t))
    }
    fn frame_at_size(&self, item: ItemId, footage: &Footage, t: Tick, width: u32, height: u32) -> Option<Arc<Image>> {
        self.read(footage, || self.source.frame_at_size(item, footage, t, width, height))
    }
    fn frame_with(&self, item: ItemId, footage: &Footage, t: Tick, size: Option<(u32, u32)>, float: FloatCurve) -> Option<Arc<Image>> {
        self.read(footage, || self.source.frame_with(item, footage, t, size, float))
    }
    fn frame_rows(&self, item: ItemId, footage: &Footage, t: Tick, size: Option<(u32, u32)>, float: FloatCurve, rows: (i64, i64)) -> Option<Arc<Image>> {
        self.read(footage, || self.source.frame_rows(item, footage, t, size, float, rows))
    }
    fn reads_rows(&self, footage: &Footage, t: Tick) -> bool {
        self.source.reads_rows(footage, t)
    }
    fn frame8(&self, item: ItemId, footage: &Footage, t: Tick, size: Option<(u32, u32)>, float: FloatCurve) -> Option<Arc<Frame8>> {
        self.read(footage, || self.source.frame8(item, footage, t, size, float))
    }
    fn vector_frame(&self, item: ItemId, footage: &Footage, scale: f64) -> Option<Arc<Image>> {
        self.read(footage, || self.source.vector_frame(item, footage, scale))
    }
    fn model(&self, item: ItemId, footage: &Footage) -> Option<Arc<effectcraft_model::Model>> {
        self.read(footage, || self.source.model(item, footage))
    }
    fn audio(&self, item: ItemId, footage: &Footage, t: Tick, frames: usize, rate: u32) -> Option<Vec<f32>> {
        self.read(footage, || self.source.audio(item, footage, t, frames, rate))
    }
    fn try_audio(&self, item: ItemId, footage: &Footage, t: Tick, frames: usize, rate: u32) -> Result<Option<Vec<f32>>, String> {
        self.read(footage, || Some(self.source.try_audio(item, footage, t, frames, rate))).unwrap_or(Ok(None))
    }
    fn aux(&self, item: ItemId, footage: &Footage, t: Tick) -> Option<Arc<AuxChannels>> {
        self.read(footage, || self.source.aux(item, footage, t))
    }
    fn aux_for(&self, item: ItemId, footage: &Footage, t: Tick, need: &AuxNeed) -> Option<Arc<AuxChannels>> {
        self.read(footage, || self.source.aux_for(item, footage, t, need))
    }
    fn aux_names(&self, item: ItemId, footage: &Footage, t: Tick) -> Option<Arc<AuxChannels>> {
        self.read(footage, || self.source.aux_names(item, footage, t))
    }
    fn clock_problem(&self, footage: &Footage) -> Option<String> {
        self.read(footage, || self.source.clock_problem(footage))
    }
    fn called_off(&self) -> bool {
        self.is_closed() || self.source.called_off()
    }
    /// (`cancel` is the caller's own flag: the project's would hide it from the decoders)
    fn cancellable(&self, cancel: &Arc<AtomicBool>, f: &mut dyn FnMut()) {
        self.source.cancellable(cancel, f)
    }
    fn recording(&self, reads: &ReadLog, f: &mut dyn FnMut()) {
        self.source.recording(reads, f)
    }
    fn problem(&self, footage: &Footage) -> Option<String> {
        self.source.problem(footage)
    }
    fn render_problem(&self, footage: &Footage, usage: RenderRead) -> Option<String> {
        self.source.render_problem(footage, usage)
    }
    fn item_problem(&self, item: &Item) -> Option<String> {
        self.source.item_problem(item)
    }
    fn forget(&self, path: &str) {
        self.source.forget(path)
    }
    fn purge(&self) {
        self.source.purge()
    }
    fn cache_budget(&self) -> Option<usize> {
        self.source.cache_budget()
    }
    fn set_cache_budget(&self, bytes: usize) {
        self.source.set_cache_budget(bytes)
    }
    fn set_aux_footage(&self, paths: &[String]) {
        self.source.set_aux_footage(paths)
    }
    fn set_aux_needs(&self, needs: &[(String, AuxNeed)]) {
        self.source.set_aux_needs(needs)
    }
    fn set_disk_cache(&self, cache: Option<Arc<DiskCache>>) {
        self.source.set_disk_cache(cache)
    }
    fn set_localizer(&self, config: Option<LocalizeConfig>) {
        self.source.set_localizer(config)
    }
    fn localize_status(&self) -> Option<LocalizeReport> {
        self.source.localize_status()
    }
    fn set_conform_folder(&self, folder: Option<PathBuf>) {
        self.source.set_conform_folder(folder)
    }
}
