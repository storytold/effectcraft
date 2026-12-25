//! Why a strict render fails: a picture it needs and can't read.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

/// The first picture a strict job could not read. Its frames, nested renderers and expressions
/// share it ([`Renderer::vector_failure`](crate::Renderer::vector_failure)).
#[derive(Debug)]
pub struct StrictFailure {
    why: OnceLock<String>,
    job: u64,
}

impl Default for StrictFailure {
    /// That of a new job.
    fn default() -> StrictFailure {
        static JOBS: AtomicU64 = AtomicU64::new(0);
        StrictFailure { why: OnceLock::new(), job: JOBS.fetch_add(1, Ordering::Relaxed) }
    }
}

impl StrictFailure {
    /// A separate note for work of the same job that may prove not to be needed: what is noted
    /// there doesn't fail the job.
    pub fn apart(&self) -> StrictFailure {
        StrictFailure { why: OnceLock::new(), job: self.job }
    }

    /// A number no other job of this process has.
    pub fn job(&self) -> u64 {
        self.job
    }

    /// Notes `why`, unless something is noted already.
    pub fn note(&self, why: impl FnOnce() -> String) {
        self.why.get_or_init(why);
    }

    pub fn get(&self) -> Option<&String> {
        self.why.get()
    }

    pub fn into_inner(self) -> Option<String> {
        self.why.into_inner()
    }
}
