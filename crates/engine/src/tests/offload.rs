//! A job worker that a test runs when it wants, so it can edit the project while a job is out.

/// Jobs recorded by the session (the browser's job workers), run on demand in a second session
/// through JSON.
#[derive(Default)]
pub(crate) struct Deferred(pub(crate) std::sync::Mutex<Vec<(crate::offload::WorkerRequest, std::sync::Arc<crate::offload::Inbox>)>>);

impl crate::offload::Offload for Deferred {
    fn start(&self, req: crate::offload::WorkerRequest, inbox: std::sync::Arc<crate::offload::Inbox>) -> Result<(), String> {
        self.0.lock().unwrap().push((req, inbox));
        Ok(())
    }
    fn cancel(&self, _: u64) {}
}

impl Deferred {
    pub(crate) fn kinds(&self) -> Vec<crate::offload::JobKind> {
        self.0.lock().unwrap().iter().map(|(r, _)| r.job.kind()).collect()
    }

    /// Answer the recorded jobs as a worker whose job failed with `error` does.
    pub(crate) fn fail(&self, error: &str) {
        for (_, inbox) in std::mem::take(&mut *self.0.lock().unwrap()) {
            inbox.push(crate::offload::WorkerReply::Failed { error: error.into() });
            inbox.push(crate::offload::WorkerReply::Done);
        }
    }

    /// Run the recorded jobs in a worker session (sharing `footage`).
    pub(crate) fn run(&self, footage: std::sync::Arc<dyn effectcraft_render::FootageSource>) {
        let jobs = std::mem::take(&mut *self.0.lock().unwrap());
        for (req, inbox) in jobs {
            let req: crate::offload::WorkerRequest = serde_json::from_str(&serde_json::to_string(&req).unwrap()).unwrap();
            let mut w = crate::Session { footage: footage.clone(), ..Default::default() };
            let post: crate::offload::Post = std::rc::Rc::new(move |r| inbox.push(serde_json::from_str(&serde_json::to_string(&r).unwrap()).unwrap()));
            crate::offload::run_request(&mut w, req, &post);
        }
    }
}
