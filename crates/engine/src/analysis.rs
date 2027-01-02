pub mod camera_track;
pub(crate) mod frames_key;
pub mod job;
pub mod mask_track;
pub mod models;
pub mod roto;
pub mod tracking;
pub mod warp;

type Target = (effectcraft_project::ItemId, effectcraft_project::LayerId, effectcraft_project::Uid);

/// Queued effects that were skipped because the analysis they lack is there or would come back
/// with the next Redo. Redo or a later edit can change that, so they are looked at again when the
/// session has changed since, not in every frame.
#[derive(Default)]
pub struct Held {
    revision: u64,
    targets: Vec<Target>,
}

impl Held {
    pub(crate) fn clear(&mut self) {
        self.targets.clear();
    }

    /// Whether the session has changed since these were set aside, so they are due to be looked at.
    pub fn is_due(&self, revision: u64) -> bool {
        !self.targets.is_empty() && self.revision != revision
    }
}

/// Undo may have restored an analysis, or just undone it. In the latter case
/// starting it again would write a new edit over the user's Redo step.
fn has_or_gets_result(s: &crate::Session, has_result: &impl Fn(&effectcraft_project::Project) -> bool) -> bool {
    has_result(&s.project) || s.history.redo.last().is_some_and(|(_, next)| has_result(next))
}

/// The next queued effect that needs an analysis. One that has its result, or gets it with the
/// next Redo, is set aside in `held` (not dropped) and comes back with the next change of the
/// session: after a Redo, or an edit, it may lack it.
fn next_to_analyse(
    s: &crate::Session,
    pending: &mut Vec<Target>,
    held: &mut Held,
    has_result: impl Fn(&effectcraft_project::Project, Target) -> bool,
) -> Option<Target> {
    if held.revision != s.revision {
        for t in held.targets.drain(..) {
            if !pending.contains(&t) {
                pending.push(t);
            }
        }
    }
    while !pending.is_empty() {
        let t = pending.remove(0);
        if !has_or_gets_result(s, &|p| has_result(p, t)) {
            return Some(t);
        }
        held.revision = s.revision;
        if !held.targets.contains(&t) {
            held.targets.push(t);
        }
    }
    None
}
