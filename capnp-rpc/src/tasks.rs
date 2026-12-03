//! In-flight call tasks.
//!
//! ## Why a task table instead of an executor
//!
//! A capability's `call` returns a future that may genuinely wait: on I/O, on a lock
//! held by another thread, on a timer — or, most importantly, on a *callback it just
//! invoked on the peer*. That last case is why this cannot be a synchronous dispatch:
//! the answer arrives on another frame, which something else has to keep reading.
//!
//! Each call is therefore `tokio::spawn`ed. The runtime drives it, and the transport
//! keeps handling frames meanwhile. A spawned task wakes its own waker, which is the
//! whole point of handing the scheduling to tokio.
//!
//! ## Cancellation
//!
//! A `Finish` naming a question whose call is still running means the peer no longer
//! wants the answer. [`TaskTable::cancel`] aborts the task; dropping a future is the
//! only cancellation mechanism Rust has, and abort does exactly that.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use capnp::error::{Error, Result};

/// What a finished call produced: the reply plus the answer-table state.
#[derive(Debug)]
pub struct CallOutcome {
    /// The question this call answered.
    pub question: u32,
    /// The encoded `Return` frame.
    pub reply: std::sync::Arc<Vec<u8>>,
    /// The export naming the result's root capability, if it had one.
    pub export: Option<u32>,
    /// The result, retained until `Finish` so transforms can be resolved into it.
    pub retained: Option<crate::tables::AnswerResult>,
}

/// Calls whose futures are running.
#[derive(Clone, Default)]
pub struct TaskTable {
    /// Question id to abort handle. The handle is what lets a `Finish` stop the work;
    /// keeping only the `JoinHandle` would mean awaiting it, which a caller of `handle`
    /// cannot do.
    running: Arc<Mutex<HashMap<u32, tokio::task::AbortHandle>>>,
    /// How many tasks have been started, for observability.
    ///
    /// Atomic rather than a locked counter: it only ever increases and no decision
    /// depends on reading it alongside other state.
    started: Arc<AtomicU64>,
}

impl core::fmt::Debug for TaskTable {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("TaskTable")
            .field("running", &self.len())
            .finish_non_exhaustive()
    }
}

impl TaskTable {
    /// An empty table.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Spawns `future` under `question`.
    ///
    /// The table keeps an abort handle so a later `Finish` can stop the call. The task
    /// itself is responsible for removing its own entry when it completes; leaving that
    /// to the table would need the task to reach back into it, which is the same
    /// bookkeeping a different way.
    ///
    /// # Errors
    /// [`Error::BuildFailed`] when the table's lock is poisoned.
    pub fn spawn<F>(&self, question: u32, future: F) -> Result<()>
    where
        F: std::future::Future<Output = ()> + Send + 'static,
    {
        let handle = tokio::spawn(future);
        {
            let mut running = self
                .running
                .lock()
                .map_err(|_| Error::BuildFailed("task table is poisoned"))?;
            running.insert(question, handle.abort_handle());
            // The guard ends here rather than at the function's end: the counter below
            // is updated without a lock, and two locks held at once would be a
            // lock-ordering rule waiting for the next caller to violate it.
        }
        // A monotonic counter with no invariant to protect together with anything else,
        // so a lock buys nothing — and `started()` is saved from reporting a poison as
        // a zero count.
        self.started.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    /// Forgets `question`, returning whether a task was recorded for it.
    ///
    /// The task may already have finished; this only cleans the bookkeeping. Returning
    /// the abort handle would be simpler, but a caller that drops it without aborting
    /// cannot tell the difference between "finished" and "still running" — so this
    /// reports what the *table* knew.
    ///
    /// # Errors
    /// [`Error::BuildFailed`] when the table's lock is poisoned.
    pub fn finished(&self, question: u32) -> Result<bool> {
        let mut running = self
            .running
            .lock()
            .map_err(|_| Error::BuildFailed("task table is poisoned"))?;
        Ok(running.remove(&question).is_some())
    }

    /// Aborts the task for `question`, returning whether one was running.
    ///
    /// # Errors
    /// [`Error::BuildFailed`] when the table's lock is poisoned.
    pub fn cancel(&self, question: u32) -> Result<bool> {
        let mut running = self
            .running
            .lock()
            .map_err(|_| Error::BuildFailed("task table is poisoned"))?;
        let Some(handle) = running.remove(&question) else {
            return Ok(false);
        };
        handle.abort();
        Ok(true)
    }

    /// Whether a task is recorded for `question`.
    ///
    /// # Errors
    /// [`Error::BuildFailed`] when the table's lock is poisoned.
    pub fn has_question(&self, question: u32) -> Result<bool> {
        let running = self
            .running
            .lock()
            .map_err(|_| Error::BuildFailed("task table is poisoned"))?;
        Ok(running.contains_key(&question))
    }

    /// Number of recorded tasks.
    #[must_use]
    pub fn len(&self) -> usize {
        self.running.lock().map_or(0, |t| t.len())
    }

    /// Whether no task is recorded.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// How many tasks have been started over this table's life.
    #[must_use]
    pub fn started(&self) -> u64 {
        self.started.load(Ordering::Relaxed)
    }
}

// Miri cannot build tokio's I/O reactor (`kqueue` on macOS), so no test that needs a
// runtime can run under it. The table's logic is still exercised by the normal suite.
#[cfg(all(test, not(miri)))]
mod tests {
    use super::*;

    /// A spawned task runs to completion and its entry can be cleared.
    #[tokio::test(flavor = "current_thread")]
    async fn a_spawned_task_runs_and_reports_completion() {
        let table = TaskTable::new();
        let done = Arc::new(Mutex::new(false));
        let flag = done.clone();
        table
            .spawn(7, async move {
                *flag.lock().unwrap() = true;
            })
            .unwrap();

        // Give the runtime a chance to run it.
        tokio::task::yield_now().await;
        assert!(*done.lock().unwrap(), "the task ran");
        assert!(table.has_question(7).unwrap(), "the table still records it");
        assert!(table.finished(7).unwrap(), "the entry is cleared once");
        assert!(
            !table.finished(7).unwrap(),
            "clearing twice reports nothing"
        );
    }

    /// A pending task stays recorded, and aborting it stops it running.
    #[tokio::test(flavor = "current_thread")]
    async fn cancel_stops_a_pending_task() {
        let table = TaskTable::new();
        let done = Arc::new(Mutex::new(false));
        let flag = done.clone();
        table
            .spawn(3, async move {
                // Wait for a wake that never comes, so abort is the only way out.
                std::future::pending::<()>().await;
                *flag.lock().unwrap() = true;
            })
            .unwrap();
        tokio::task::yield_now().await;

        assert!(!*done.lock().unwrap(), "the task is waiting");
        assert!(table.cancel(3).unwrap(), "a task was aborted");
        tokio::task::yield_now().await;
        assert!(!*done.lock().unwrap(), "the body never ran to its end");
        assert!(!table.has_question(3).unwrap(), "the entry is gone");
        assert!(
            !table.cancel(3).unwrap(),
            "nothing to abort the second time"
        );
    }

    /// The counter records every spawn, and survives the task finishing.
    ///
    /// `len()` reports what is running; `started()` reports how much work the connection
    /// has done. A version that decremented, or that only counted live tasks, would make
    /// observability measure the wrong thing.
    #[tokio::test(flavor = "current_thread")]
    async fn the_started_count_is_monotonic() {
        let table = TaskTable::new();
        assert_eq!(table.started(), 0, "a fresh table has started nothing");

        table.spawn(1, async {}).unwrap();
        table.spawn(2, async {}).unwrap();
        assert_eq!(table.started(), 2);

        table.finished(1).unwrap();
        table.finished(2).unwrap();
        assert_eq!(
            table.started(),
            2,
            "clearing entries must not reduce the started count"
        );
        assert_eq!(table.len(), 0, "while nothing is running");
    }

    #[test]
    fn task_table_is_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<TaskTable>();
    }
}
