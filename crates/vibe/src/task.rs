//! A spawned task and its owner (Rust rules, "Every spawned task has an
//! owner"): the handle is held by a value, and the task ends with it.

/// A task with an owner: dropped (and so aborted) with the value that holds
/// it (Rust rules, "Every spawned task has an owner").
#[derive(Debug)]
pub struct OwnedTask(Option<tokio::task::JoinHandle<()>>);

impl OwnedTask {
    pub fn new(handle: tokio::task::JoinHandle<()>) -> Self {
        Self(Some(handle))
    }

    /// Waits for the task to end, at most `wait`; a task still running then,
    /// or when this wait is itself dropped, is aborted. The handle stays in
    /// `self` for that: a `JoinHandle` that is merely dropped detaches its
    /// task, it does not end it, so the abort is `Drop`'s, below.
    pub async fn wait(mut self, wait: std::time::Duration) {
        if let Some(handle) = self.0.as_mut() {
            drop(tokio::time::timeout(wait, handle).await);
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
