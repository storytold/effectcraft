pub mod camera_track;
pub(crate) mod frames_key;
pub mod job;
pub mod mask_track;
pub mod models;
pub mod roto;
pub mod tracking;
pub mod warp;

/// Undo may have restored an analysis, or just undone it. In the latter case
/// starting it again would write a new edit over the user's Redo step.
fn needs_analysis(s: &crate::Session, has_result: impl Fn(&effectcraft_project::Project) -> bool) -> bool {
    !has_result(&s.project) && !s.history.redo.last().is_some_and(|(_, next)| has_result(next))
}
