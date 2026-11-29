//! A spawned task and its owner (Rust rules, "Every spawned task has an
//! owner"): the handle is held by a value, and the task ends with it.

/// A task with an owner: dropped (and so aborted) with the value that holds
/// it (Rust rules, "Every spawned task has an owner").
#[derive(Debug)]
pub struct OwnedTask(Option<tokio::task::JoinHandle<()>>);

impl OwnedTask {
    /// Starts `future` as a task and returns its owner: the one way the
    /// program starts a task. The task ends when the owner is dropped.
    pub fn spawn<F>(future: F) -> Self
    where
        F: std::future::Future<Output = ()> + Send + 'static,
    {
        Self(Some(tokio::spawn(future)))
    }

    /// The owner of a task already started (the runner's, whose handles are
    /// made beside other work).
    pub fn new(handle: tokio::task::JoinHandle<()>) -> Self {
        Self(Some(handle))
    }

    /// Waits for the task to end, at most `wait`; a task still running then,
    /// or when this wait is itself dropped, is aborted. The handle stays in
    /// `self` for that: a `JoinHandle` that is merely dropped detaches its
    /// task, it does not end it, so the abort is `Drop`'s, below.
    pub async fn wait(self, wait: std::time::Duration) {
        self.ended_within(wait).await;
    }

    /// As [`OwnedTask::wait`], and answers whether the task ended in time.
    pub async fn ended_within(mut self, wait: std::time::Duration) -> bool {
        match self.0.as_mut() {
            Some(handle) => tokio::time::timeout(wait, handle).await.is_ok(),
            None => true,
        }
    }
}

impl Drop for OwnedTask {
    fn drop(&mut self) {
        if let Some(handle) = &self.0 {
            handle.abort();
        }
    }
}
