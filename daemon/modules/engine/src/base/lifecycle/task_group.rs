use std::future::Future;

use parking_lot::Mutex;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tracing::warn;

#[derive(Default)]
struct State {
    closed: bool,
    handles: Vec<JoinHandle<()>>,
}

/// Owns a cancellation token and the tasks that run under it.
///
/// Tasks are registered with [`TaskGroup::spawn`]. [`TaskGroup::shutdown`] closes the group,
/// cancels the token and waits for every registered task. Dropping the group only cancels the
/// token, because dropping cannot wait for the tasks to finish.
pub struct TaskGroup {
    token: CancellationToken,
    state: Mutex<State>,
    shutdown_lock: tokio::sync::Mutex<()>,
}

impl Default for TaskGroup {
    fn default() -> Self {
        Self::new()
    }
}

impl TaskGroup {
    pub fn new() -> Self {
        Self::with_token(CancellationToken::new())
    }

    /// Uses an existing token. The group cancels this token on shutdown and drop, so a child that
    /// must not cancel its parent's token should be given a child token.
    pub fn with_token(token: CancellationToken) -> Self {
        Self {
            token,
            state: Mutex::new(State::default()),
            shutdown_lock: tokio::sync::Mutex::new(()),
        }
    }

    pub fn token(&self) -> CancellationToken {
        self.token.clone()
    }

    /// Signals cancellation without closing the group. Tasks already registered are joined by
    /// [`TaskGroup::shutdown`].
    pub fn cancel(&self) {
        self.token.cancel();
    }

    /// Registers a task, or returns `false` when the group is closed.
    pub fn spawn<F>(&self, future: F) -> bool
    where
        F: Future<Output = ()> + Send + 'static,
    {
        let mut state = self.state.lock();
        if state.closed {
            return false;
        }
        state.handles.retain(|handle| !handle.is_finished());
        state.handles.push(tokio::spawn(future));
        true
    }

    /// Closes the group, cancels the token and waits for every registered task.
    ///
    /// Calling this more than once is safe; after the first call no new task can be registered.
    /// Concurrent callers all wait until the first caller has joined the tasks.
    pub async fn shutdown(&self) {
        let _guard = self.shutdown_lock.lock().await;
        let handles = {
            let mut state = self.state.lock();
            state.closed = true;
            std::mem::take(&mut state.handles)
        };
        self.token.cancel();
        for handle in handles {
            if let Err(error) = handle.await {
                warn!(error_message = error.to_string(), "task in the task group ended abnormally");
            }
        }
    }

    // omnius-lint:debt(test-hook) remove together with the cleanup of the tests in this file
    #[cfg(test)]
    pub async fn wait_for_tasks(&self) {
        let handles = {
            let mut state = self.state.lock();
            std::mem::take(&mut state.handles)
        };
        for handle in handles {
            let _ = handle.await;
        }
    }

    // omnius-lint:debt(test-hook) remove together with the cleanup of the tests in this file
    #[cfg(test)]
    pub fn active_task_count(&self) -> usize {
        self.state.lock().handles.iter().filter(|handle| !handle.is_finished()).count()
    }
}

impl Drop for TaskGroup {
    fn drop(&mut self) {
        self.token.cancel();
    }
}

#[cfg(test)]
mod tests {
    use std::{
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
        time::Duration,
    };

    use testresult::TestResult;
    use tokio::sync::oneshot;

    use super::TaskGroup;

    #[tokio::test]
    async fn shutdown_cancels_joins_and_closes_the_group() -> TestResult {
        let group = TaskGroup::new();
        let token = group.token();
        let done = Arc::new(AtomicBool::new(false));
        let done_in_task = done.clone();
        assert!(group.spawn(async move {
            token.cancelled().await;
            tokio::time::sleep(Duration::from_millis(20)).await;
            done_in_task.store(true, Ordering::SeqCst);
        }));

        group.shutdown().await;
        assert!(done.load(Ordering::SeqCst));
        assert!(!group.spawn(async {}));
        group.shutdown().await;

        Ok(())
    }

    #[tokio::test]
    async fn drop_cancels_registered_tasks() -> TestResult {
        let group = TaskGroup::new();
        let token = group.token();
        let (tx, rx) = oneshot::channel();
        assert!(group.spawn(async move {
            token.cancelled().await;
            let _ = tx.send(());
        }));

        drop(group);
        tokio::time::timeout(Duration::from_secs(1), rx).await??;

        Ok(())
    }

    #[tokio::test]
    async fn concurrent_shutdowns_wait_for_the_same_tasks() -> TestResult {
        let group = Arc::new(TaskGroup::new());
        let token = group.token();
        let (canceled_tx, canceled_rx) = oneshot::channel();
        let done = Arc::new(AtomicBool::new(false));
        let done_in_task = done.clone();
        assert!(group.spawn(async move {
            token.cancelled().await;
            let _ = canceled_tx.send(());
            tokio::time::sleep(Duration::from_millis(100)).await;
            done_in_task.store(true, Ordering::SeqCst);
        }));

        let first = {
            let group = group.clone();
            tokio::spawn(async move {
                group.shutdown().await;
            })
        };
        tokio::time::timeout(Duration::from_secs(1), canceled_rx).await??;
        let second = {
            let group = group.clone();
            tokio::spawn(async move {
                group.shutdown().await;
            })
        };

        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(!second.is_finished(), "a second shutdown returned before the task finished");
        first.await?;
        second.await?;
        assert!(done.load(Ordering::SeqCst));

        Ok(())
    }

    #[tokio::test]
    async fn cancel_signals_tasks_without_closing_the_group() -> TestResult {
        let group = TaskGroup::new();
        let token = group.token();
        let (tx, rx) = oneshot::channel();
        assert!(group.spawn(async move {
            token.cancelled().await;
            let _ = tx.send(());
        }));

        group.cancel();
        tokio::time::timeout(Duration::from_secs(1), rx).await??;
        assert!(group.spawn(async {}));
        group.shutdown().await;

        Ok(())
    }
}
