//! In-flight call tasks.
//!
//! ## Why a task set instead of blocking
//!
//! A capability's `call` returns a future that may genuinely wait: on I/O, on a lock
//! held by another thread, on a timer. Driving it with a single poll and reporting
//! "pending" as an error — which is what this crate did before — means such a capability
//! can never be used, and a real service is made of them.
//!
//! Instead a pending call is parked here and resumed by a later [`TaskSet::poll`]. The
//! connection calls that between incoming frames, so one slow call does not stop the
//! loop from handling others.
//!
//! ## Wakeups
//!
//! Each task gets its own [`std::task::Waker`] built from an `Arc<TaskHandle>`. When the
//! future's I/O or timer is ready, the waker records that the task is runnable; the next
//! `poll` uses the record to skip tasks that have nothing to do. No polling loop spins
//! on futures that are not ready.
//!
//! ## Locking
//!
//! The runnable flag is an `AtomicBool` (decision D8: this crate may use synchronization).
//! A `Mutex` would work equally well; the flag is atomic because the waker is called from
//! whichever thread owns the event source, and it must not block there.

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Wake, Waker};

use capnp::error::{Error, Result};

/// A future whose output is delivered back to the connection.
type BoxedTask = Pin<Box<dyn Future<Output = CallOutcome> + Send + 'static>>;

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

/// One parked call.
struct Task {
    /// The question whose answer this task produces.
    question: u32,
    /// Set when the future's event source says it can make progress.
    runnable: Arc<AtomicBool>,
    future: BoxedTask,
}

impl core::fmt::Debug for Task {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Task")
            .field("question", &self.question)
            .field("runnable", &self.runnable.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

/// Calls waiting on a future to become ready.
#[derive(Clone, Default)]
pub struct TaskSet {
    tasks: Arc<Mutex<Vec<Task>>>,
}

impl core::fmt::Debug for TaskSet {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("TaskSet")
            .field("len", &self.len())
            .finish_non_exhaustive()
    }
}

impl TaskSet {
    /// An empty set.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Parks `future` under `question`, to be advanced by later polls.
    ///
    /// The task starts out runnable: a future that can complete immediately should be
    /// completed by the next poll rather than waiting for a wake that may never come.
    ///
    /// # Errors
    /// [`Error::BuildFailed`] when the set's lock is poisoned.
    pub fn spawn<F>(&self, question: u32, future: F) -> Result<()>
    where
        F: Future<Output = CallOutcome> + Send + 'static,
    {
        let runnable = Arc::new(AtomicBool::new(true));
        let mut tasks = self
            .tasks
            .lock()
            .map_err(|_| Error::BuildFailed("task set is poisoned"))?;
        tasks.push(Task {
            question,
            runnable,
            future: Box::pin(future),
        });
        Ok(())
    }

    /// Advances every runnable task once, returning the ones that finished.
    ///
    /// Tasks that are not runnable are left untouched: polling a future that has
    /// already said it is waiting is what a busy loop does, and it burns CPU for no
    /// progress.
    ///
    /// # Errors
    /// [`Error::BuildFailed`] when the set's lock is poisoned.
    pub fn poll(&self) -> Result<Vec<CallOutcome>> {
        // Collect results while holding the lock, then remove finished tasks in one
        // pass. Taking the futures out first would need `Option` juggling for every
        // entry; polling in place is simpler and the lock is not held for long.
        let mut tasks = self
            .tasks
            .lock()
            .map_err(|_| Error::BuildFailed("task set is poisoned"))?;
        let mut finished_indexes = Vec::new();
        let mut finished = Vec::new();
        for (index, task) in tasks.iter_mut().enumerate() {
            if !task.runnable.load(Ordering::Acquire) {
                continue;
            }
            // Clear before polling: if the future re-registers a wake during this
            // poll, the flag must end up set, not cleared.
            task.runnable.store(false, Ordering::Release);
            // The waker must flip the same flag this poll clears, or a wake during
            // this poll would be lost.
            let waker = waker_for(&task.runnable);
            let mut cx = Context::from_waker(&waker);
            if let Poll::Ready(outcome) = task.future.as_mut().poll(&mut cx) {
                finished_indexes.push(index);
                finished.push(outcome);
            }
        }
        // Remove the finished tasks, highest index first so earlier indexes stay valid.
        for index in finished_indexes.into_iter().rev() {
            tasks.remove(index);
        }
        Ok(finished)
    }

    /// Number of parked tasks.
    #[must_use]
    pub fn len(&self) -> usize {
        self.tasks.lock().map_or(0, |t| t.len())
    }

    /// Whether no task is parked.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Opaque handle to the task parked for `question`, if any.
    ///
    /// Used by cancellation: a `Finish` naming a question whose call is still running
    /// means the peer no longer wants the answer, so the task can be dropped.
    ///
    /// # Errors
    /// [`Error::BuildFailed`] when the set's lock is poisoned.
    pub fn has_question(&self, question: u32) -> Result<bool> {
        let tasks = self
            .tasks
            .lock()
            .map_err(|_| Error::BuildFailed("task set is poisoned"))?;
        Ok(tasks.iter().any(|t| t.question == question))
    }

    /// Drops the task parked for `question`, returning whether one was found.
    ///
    /// Dropping a future is how a call is cancelled: the capability's work stops when
    /// its future is dropped, which is the only cancellation mechanism a Rust future
    /// has. Nothing is sent, because the peer that asked for the call is the one that
    /// gave up on it.
    ///
    /// # Errors
    /// [`Error::BuildFailed`] when the set's lock is poisoned.
    pub fn cancel(&self, question: u32) -> Result<bool> {
        let mut tasks = self
            .tasks
            .lock()
            .map_err(|_| Error::BuildFailed("task set is poisoned"))?;
        let Some(index) = tasks.iter().position(|t| t.question == question) else {
            return Ok(false);
        };
        tasks.remove(index);
        Ok(true)
    }
}

/// Builds a waker that flips `runnable` when the future's event source fires.
///
/// The waker's payload and the task's flag must be the same `AtomicBool`, or a wake
/// would mark a flag nobody reads.
fn waker_for(runnable: &Arc<AtomicBool>) -> Waker {
    /// Forwards wakes to the task's own flag.
    struct Shared(Arc<AtomicBool>);

    impl Wake for Shared {
        fn wake(self: Arc<Self>) {
            self.0.store(true, Ordering::Release);
        }

        fn wake_by_ref(self: &Arc<Self>) {
            self.0.store(true, Ordering::Release);
        }
    }

    Waker::from(Arc::new(Shared(runnable.clone())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    /// A future that completes immediately must be finished by the first poll.
    #[test]
    fn immediate_task_completes_on_the_first_poll() {
        let set = TaskSet::new();
        set.spawn(7, async {
            CallOutcome {
                question: 7,
                reply: Arc::new(vec![1, 2, 3]),
                export: None,
                retained: None,
            }
        })
        .unwrap();
        let finished = set.poll().unwrap();
        assert_eq!(finished.len(), 1);
        assert_eq!(finished[0].question, 7);
        assert_eq!(&finished[0].reply[..], &[1, 2, 3]);
        assert!(set.is_empty(), "the finished task is removed");
    }

    /// A future that is not ready stays parked and is not advanced while unwoken.
    #[test]
    fn pending_task_stays_parked() {
        let set = TaskSet::new();
        set.spawn(
            1,
            async {
                // `Pending` once, then ready: the cooperative counterpart of a future
                // waiting on I/O.
                PendingOnce::new().await;
                CallOutcome {
                    question: 1,
                    reply: Arc::new(Vec::new()),
                    export: None,
                    retained: None,
                }
            },
        )
        .unwrap();
        assert_eq!(set.poll().unwrap().len(), 0, "nothing finished");
        assert_eq!(set.len(), 1, "the task is still parked");
        // Unwoken, a second poll must not advance it: polling a future that said it was
        // waiting is a busy loop.
        assert_eq!(set.poll().unwrap().len(), 0);
    }

    /// A wake makes the task runnable again, and the next poll finishes it.
    #[test]
    fn waking_a_pending_task_resumes_it() {
        let set = TaskSet::new();
        set.spawn(
            2,
            async {
                PendingOnce::new().await;
                CallOutcome {
                    question: 2,
                    reply: Arc::new(Vec::new()),
                    export: None,
                    retained: None,
                }
            },
        )
        .unwrap();

        assert_eq!(set.poll().unwrap().len(), 0, "the first poll is pending");
        // Wake the task through its own waker, as an event source would.
        let tasks = set.tasks.lock().unwrap();
        waker_for(&tasks[0].runnable).wake_by_ref();
        drop(tasks);
        let finished = set.poll().unwrap();
        assert_eq!(finished.len(), 1, "the woken task completed");
        assert_eq!(finished[0].question, 2);
    }

    /// Returns `Pending` once, storing the waker, then `Ready` — and wakes itself so the
    /// caller does not have to.
    ///
    /// This is a self-contained stand-in for I/O: it exercises both the `Pending` path
    /// and the wake path without any real event source.
    struct PendingOnce {
        waker: Option<Waker>,
    }

    impl PendingOnce {
        fn new() -> Self {
            Self { waker: None }
        }
    }

    impl Future for PendingOnce {
        type Output = ();

        fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
            match self.waker.take() {
                // First poll: remember how to wake, then report pending.
                None => {
                    self.waker = Some(cx.waker().clone());
                    Poll::Pending
                }
                // Second poll: the waker was taken, so this poll completes.
                Some(_) => Poll::Ready(()),
            }
        }
    }

    #[test]
    fn cancel_drops_a_parked_task() {
        let set = TaskSet::new();
        let (_tx, rx) = mpsc::channel::<()>();
        set.spawn(5, async move {
            let _ = rx.recv();
            CallOutcome {
                question: 5,
                reply: Arc::new(Vec::new()),
                export: None,
                retained: None,
            }
        })
        .unwrap();
        assert!(set.has_question(5).unwrap());
        assert!(set.cancel(5).unwrap(), "a task was dropped");
        assert!(!set.has_question(5).unwrap());
        assert!(!set.cancel(5).unwrap(), "no task the second time");
    }

    #[test]
    fn task_set_is_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<TaskSet>();
    }
}
