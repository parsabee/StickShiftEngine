// Copyright (c) 2026 Parsa Bagheri
//
// This software is released under the Apache-2.0 License.

//! [`Pending<T>`]: the result of work that finishes later, and the
//! [`Completer<T>`] the work finishes it with.
//!
//! A pending result can be polled ([`Pending::state`], [`Pending::try_take`]),
//! awaited (it is a [`Future`]), handed a callback ([`Pending::on_ready`]), or,
//! where blocking is acceptable, waited for ([`Pending::wait`]). Dropping it
//! asks the work to stop ([`Pending::cancel`]).

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, Waker};

/// Why a task has no value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskError {
    /// It was cancelled before it finished.
    Cancelled,
    /// The work panicked. The panic's message.
    Panicked(String),
    /// The work's [`Completer`] was dropped without finishing it.
    Abandoned,
    /// The work failed, for this reason.
    Failed(String),
    /// The result was already taken by [`Pending::try_take`].
    Taken,
}

impl fmt::Display for TaskError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cancelled => f.write_str("the task was cancelled"),
            Self::Panicked(message) => write!(f, "the task panicked: {message}"),
            Self::Abandoned => f.write_str("the task was dropped without finishing"),
            Self::Failed(reason) => write!(f, "the task failed: {reason}"),
            Self::Taken => f.write_str("the task's result was already taken"),
        }
    }
}

impl std::error::Error for TaskError {}

/// Where a task is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskState {
    /// Not finished.
    Pending,
    /// Finished with a value, not yet taken.
    Ready,
    /// Finished without a value, not yet taken.
    Failed,
    /// Finished, and its result has been taken.
    Taken,
}

type Callback<T> = Box<dyn FnOnce(Result<T, TaskError>) + Send>;

enum Slot<T> {
    Waiting {
        waker: Option<Waker>,
        callback: Option<Callback<T>>,
    },
    Done(Result<T, TaskError>),
    Taken,
}

struct Shared<T> {
    slot: Mutex<Slot<T>>,
    done: Condvar,
    cancelled: AtomicBool,
}

impl<T> Shared<T> {
    fn new(slot: Slot<T>) -> Arc<Self> {
        Arc::new(Self {
            slot: Mutex::new(slot),
            done: Condvar::new(),
            cancelled: AtomicBool::new(false),
        })
    }

    /// The slot, even if a callback panicked while holding it: the slot itself
    /// is always in a valid state.
    fn lock(&self) -> MutexGuard<'_, Slot<T>> {
        self.slot.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn finish(&self, result: Result<T, TaskError>) {
        let mut slot = self.lock();
        let Slot::Waiting { waker, callback } = std::mem::replace(&mut *slot, Slot::Taken) else {
            // A completer finishes once, so this cannot happen; keep what is there.
            return;
        };
        if let Some(callback) = callback {
            // `on_ready` consumed the `Pending`: nobody else can see the slot.
            drop(slot);
            callback(result);
            return;
        }
        *slot = Slot::Done(result);
        drop(slot);
        self.done.notify_all();
        if let Some(waker) = waker {
            waker.wake();
        }
    }
}

/// A new pending result and the completer that finishes it.
pub fn pending<T>() -> (Pending<T>, Completer<T>) {
    let shared = Shared::new(Slot::Waiting {
        waker: None,
        callback: None,
    });
    (
        Pending {
            shared: Some(Arc::clone(&shared)),
        },
        Completer {
            shared: Some(shared),
        },
    )
}

/// The result of work that finishes later.
///
/// Dropping a `Pending` before it finishes cancels the work, as
/// [`cancel`](Self::cancel) does.
#[must_use = "dropping a Pending cancels its work"]
pub struct Pending<T> {
    // `None` only after `on_ready` has handed it to the callback.
    shared: Option<Arc<Shared<T>>>,
}

impl<T> Pending<T> {
    /// A result that is already here.
    pub fn ready(value: T) -> Self {
        Self {
            shared: Some(Shared::new(Slot::Done(Ok(value)))),
        }
    }

    /// A result that already failed.
    pub fn failed(error: TaskError) -> Self {
        Self {
            shared: Some(Shared::new(Slot::Done(Err(error)))),
        }
    }

    fn shared(&self) -> &Shared<T> {
        self.shared
            .as_deref()
            .expect("a Pending is only emptied by on_ready, which consumes it")
    }

    /// Where the work is. Never waits.
    pub fn state(&self) -> TaskState {
        match &*self.shared().lock() {
            Slot::Waiting { .. } => TaskState::Pending,
            Slot::Done(Ok(_)) => TaskState::Ready,
            Slot::Done(Err(_)) => TaskState::Failed,
            Slot::Taken => TaskState::Taken,
        }
    }

    /// Whether the work has finished, with or without a value.
    pub fn is_done(&self) -> bool {
        self.state() != TaskState::Pending
    }

    /// The result, once: `None` while the work is pending, and again after the
    /// result has been taken. Never waits.
    pub fn try_take(&mut self) -> Option<Result<T, TaskError>> {
        let mut slot = self.shared().lock();
        match std::mem::replace(&mut *slot, Slot::Taken) {
            Slot::Done(result) => Some(result),
            other => {
                *slot = other;
                None
            }
        }
    }

    /// Blocks the calling thread until the work finishes, and returns its
    /// result. On the engine's own threads, prefer polling or a callback.
    pub fn wait(self) -> Result<T, TaskError> {
        let shared = self.shared();
        let mut slot = shared.lock();
        while matches!(*slot, Slot::Waiting { .. }) {
            slot = shared
                .done
                .wait(slot)
                .unwrap_or_else(PoisonError::into_inner);
        }
        match std::mem::replace(&mut *slot, Slot::Taken) {
            Slot::Done(result) => result,
            _ => Err(TaskError::Taken),
        }
    }

    /// Asks the work to stop. Work that has not started will not start; work
    /// that is running stops if it checks ([`Completer::is_cancelled`]). A
    /// cancelled task ends with [`TaskError::Cancelled`] unless it finished
    /// first.
    pub fn cancel(&self) {
        self.shared().cancelled.store(true, Ordering::Release);
    }

    /// Calls `callback` with the result: at once, on this thread, if the work
    /// has finished, and otherwise on the thread that finishes it, so the
    /// callback must be quick and thread-safe. Consumes the `Pending` without
    /// cancelling the work.
    pub fn on_ready(mut self, callback: impl FnOnce(Result<T, TaskError>) + Send + 'static) {
        let shared = self.shared.take().expect("on_ready consumes the Pending");
        let mut slot = shared.lock();
        match std::mem::replace(&mut *slot, Slot::Taken) {
            Slot::Waiting { .. } => {
                *slot = Slot::Waiting {
                    waker: None,
                    callback: Some(Box::new(callback)),
                };
            }
            Slot::Done(result) => {
                drop(slot);
                callback(result);
            }
            Slot::Taken => {
                drop(slot);
                callback(Err(TaskError::Taken));
            }
        }
    }
}

impl<T> Drop for Pending<T> {
    fn drop(&mut self) {
        if let Some(shared) = &self.shared {
            shared.cancelled.store(true, Ordering::Release);
        }
    }
}

impl<T> fmt::Debug for Pending<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Pending")
            .field("state", &self.state())
            .finish()
    }
}

impl<T> Future for Pending<T> {
    type Output = Result<T, TaskError>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let mut slot = self.get_mut().shared().lock();
        match &mut *slot {
            Slot::Waiting { waker, .. } => {
                match waker {
                    Some(w) if w.will_wake(cx.waker()) => {}
                    _ => *waker = Some(cx.waker().clone()),
                }
                Poll::Pending
            }
            Slot::Done(_) => match std::mem::replace(&mut *slot, Slot::Taken) {
                Slot::Done(result) => Poll::Ready(result),
                _ => unreachable!(),
            },
            Slot::Taken => Poll::Ready(Err(TaskError::Taken)),
        }
    }
}

/// Finishes a [`Pending`]. Dropping it unfinished fails the result with
/// [`TaskError::Abandoned`] (or [`TaskError::Cancelled`] if it was cancelled).
#[must_use = "dropping a Completer abandons its Pending"]
pub struct Completer<T> {
    // `None` once finished.
    shared: Option<Arc<Shared<T>>>,
}

impl<T> Completer<T> {
    /// Finishes with a value.
    pub fn complete(self, value: T) {
        self.finish(Ok(value));
    }

    /// Finishes without a value.
    pub fn fail(self, error: TaskError) {
        self.finish(Err(error));
    }

    /// Finishes with this result.
    pub fn finish(mut self, result: Result<T, TaskError>) {
        if let Some(shared) = self.shared.take() {
            shared.finish(result);
        }
    }

    /// Whether whoever holds the `Pending` has cancelled it or dropped it.
    /// Long work checks this now and then and stops early.
    pub fn is_cancelled(&self) -> bool {
        self.shared
            .as_ref()
            .is_some_and(|s| s.cancelled.load(Ordering::Acquire))
    }
}

impl<T> Drop for Completer<T> {
    fn drop(&mut self) {
        if let Some(shared) = self.shared.take() {
            let error = if shared.cancelled.load(Ordering::Acquire) {
                TaskError::Cancelled
            } else {
                TaskError::Abandoned
            };
            shared.finish(Err(error));
        }
    }
}

impl<T> fmt::Debug for Completer<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Completer")
            .field("cancelled", &self.is_cancelled())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::task::Wake;
    use std::thread;
    use std::time::Duration;

    #[test]
    fn a_value_is_taken_once() {
        let (mut p, c) = pending::<u32>();
        assert_eq!(p.state(), TaskState::Pending);
        assert_eq!(p.try_take(), None);
        c.complete(7);
        assert_eq!(p.state(), TaskState::Ready);
        assert_eq!(p.try_take(), Some(Ok(7)));
        assert_eq!(p.state(), TaskState::Taken);
        assert_eq!(p.try_take(), None);
        assert_eq!(p.wait(), Err(TaskError::Taken));
    }

    #[test]
    fn a_failure_is_reported() {
        let (mut p, c) = pending::<u32>();
        c.fail(TaskError::Failed("no such file".into()));
        assert_eq!(p.state(), TaskState::Failed);
        assert_eq!(
            p.try_take(),
            Some(Err(TaskError::Failed("no such file".into())))
        );
    }

    #[test]
    fn a_dropped_completer_abandons_and_a_cancelled_one_cancels() {
        let (p, c) = pending::<u32>();
        drop(c);
        assert_eq!(p.wait(), Err(TaskError::Abandoned));

        let (p, c) = pending::<u32>();
        p.cancel();
        assert!(c.is_cancelled());
        drop(c);
        assert_eq!(p.wait(), Err(TaskError::Cancelled));
    }

    #[test]
    fn dropping_the_pending_cancels_the_work() {
        let (p, c) = pending::<u32>();
        assert!(!c.is_cancelled());
        drop(p);
        assert!(c.is_cancelled());
        c.complete(1); // Nobody is listening, and that is fine.
    }

    #[test]
    fn wait_blocks_until_another_thread_completes() {
        let (p, c) = pending::<String>();
        let worker = thread::spawn(move || {
            thread::sleep(Duration::from_millis(20));
            c.complete("done".into());
        });
        assert_eq!(p.wait(), Ok("done".into()));
        worker.join().unwrap();
    }

    #[test]
    fn on_ready_runs_at_once_or_on_the_completing_thread() {
        let (tx, rx) = mpsc::channel();
        Pending::ready(1).on_ready({
            let tx = tx.clone();
            move |r| tx.send((r, thread::current().id())).unwrap()
        });
        assert_eq!(rx.recv().unwrap(), (Ok(1), thread::current().id()));

        let (p, c) = pending::<u32>();
        p.on_ready(move |r| tx.send((r, thread::current().id())).unwrap());
        let worker = thread::spawn(move || {
            // on_ready consumed the Pending without cancelling it.
            assert!(!c.is_cancelled());
            c.complete(2);
            thread::current().id()
        });
        let worker_id = worker.join().unwrap();
        assert_eq!(rx.recv().unwrap(), (Ok(2), worker_id));
    }

    struct Flag(AtomicBool);
    impl Wake for Flag {
        fn wake(self: Arc<Self>) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    #[test]
    fn it_is_a_future_that_wakes_its_task() {
        let flag = Arc::new(Flag(AtomicBool::new(false)));
        let waker = Waker::from(Arc::clone(&flag));
        let mut cx = Context::from_waker(&waker);
        let (mut p, c) = pending::<u32>();
        assert_eq!(Pin::new(&mut p).poll(&mut cx), Poll::Pending);
        assert!(!flag.0.load(Ordering::SeqCst));
        c.complete(9);
        assert!(flag.0.load(Ordering::SeqCst));
        assert_eq!(Pin::new(&mut p).poll(&mut cx), Poll::Ready(Ok(9)));
        assert_eq!(
            Pin::new(&mut p).poll(&mut cx),
            Poll::Ready(Err(TaskError::Taken))
        );
    }
}
