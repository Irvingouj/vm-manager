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
        #[expect(
            clippy::disallowed_methods,
            reason = "the one place the program starts a task: its handle is held by the owner returned (AGENTS.md, rule 6)"
        )]
        let handle = tokio::spawn(future);
        Self(Some(handle))
    }

    /// Whether the task has ended: an owner that keeps many drops the ended
    /// ones as it adds another.
    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.0
            .as_ref()
            .is_none_or(tokio::task::JoinHandle::is_finished)
    }

    /// Waits for the task to end, at most `wait`; a task still running then,
    /// or when this wait is itself dropped, is aborted. The handle stays in
    /// `self` for that: a `JoinHandle` that is merely dropped detaches its
    /// task, it does not end it, so the abort is `Drop`'s, below.
    pub async fn wait(self, wait: std::time::Duration) {
        self.ended_within(wait).await;
    }

    /// As [`OwnedTask::wait`], and answers whether the task ended in time
    /// (by a panic too).
    pub async fn ended_within(self, wait: std::time::Duration) -> bool {
        self.ends_within(wait).await != Ended::NotInTime
    }

    /// As [`OwnedTask::wait`], and answers how the task ended: in time, by a
    /// panic, or not in time (and so aborted).
    pub async fn ends_within(mut self, wait: std::time::Duration) -> Ended {
        match self.0.as_mut() {
            Some(handle) => match tokio::time::timeout(wait, handle).await {
                Ok(Ok(())) => Ended::InTime,
                Ok(Err(_)) => Ended::Failed,
                Err(_) => Ended::NotInTime,
            },
            None => Ended::InTime,
        }
    }
}

/// How an owned task ended when it was waited for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ended {
    /// It ran to its end within the wait.
    InTime,
    /// It panicked (or was aborted by something else) within the wait.
    Failed,
    /// It was still running when the wait was over, and was aborted.
    NotInTime,
}

impl Drop for OwnedTask {
    fn drop(&mut self) {
        if let Some(handle) = &self.0 {
            handle.abort();
        }
    }
}
