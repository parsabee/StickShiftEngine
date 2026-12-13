// Copyright (c) 2026 Parsa Bagheri
//
// This software is released under the Apache-2.0 License.

//! [`Tasks`]: the engine's two worker pools, or none at all.
//!
//! - The **frame pool** runs work that must finish within the frame that
//!   started it: [`Tasks::scope`], [`Tasks::for_each_chunk_mut`] and
//!   [`Tasks::map_chunks`] return only when every job is done, so jobs may
//!   borrow from the caller. Its threads run at user-interactive priority.
//! - The **background pool** runs work that may take several frames:
//!   [`Tasks::spawn`] returns a [`Pending`] at once. Its threads run at utility
//!   priority, which macOS tends to put on the efficiency cores.
//!
//! **Inline** ([`Tasks::inline`]) has no threads: every job runs on the caller's
//! thread before the call returns. The browser always runs inline, and tests use
//! it as the reference a threaded run must match.
//!
//! **Determinism.** The chunked loops split work by index, never by which
//! thread is free: chunk `i` always holds the same items, and
//! [`map_chunks`](Tasks::map_chunks) returns its results in chunk order, so
//! a reduction over them gives the same answer with any number of threads.

use std::panic::{self, AssertUnwindSafe};

use crate::pending::{pending, Completer, Pending, TaskError};

/// How many threads each pool gets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TasksConfig {
    /// Frame-pool threads, at least 1.
    pub frame_threads: usize,
    /// Background-pool threads, at least 1.
    pub background_threads: usize,
}

impl TasksConfig {
    /// The engine's defaults for this machine: a frame-pool thread for every
    /// performance core but two (the sim and render threads keep theirs), at
    /// least one; and two to four background threads, one per efficiency core
    /// where the machine has them.
    pub fn for_this_machine() -> Self {
        let cores = crate::platform::Cores::detect();
        let background = if cores.efficiency > 0 {
            cores.efficiency
        } else {
            cores.logical / 4
        };
        Self {
            frame_threads: cores.performance.saturating_sub(2).max(1),
            background_threads: background.clamp(2, 4),
        }
    }
}

impl Default for TasksConfig {
    fn default() -> Self {
        Self::for_this_machine()
    }
}

/// Why the pools could not start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TasksError(String);

impl std::fmt::Display for TasksError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "could not start the worker pools: {}", self.0)
    }
}

impl std::error::Error for TasksError {}

/// The engine's worker pools, or inline execution. See the [module](self) docs.
pub struct Tasks {
    inner: Inner,
}

enum Inner {
    Inline,
    #[cfg(not(target_arch = "wasm32"))]
    Pools {
        frame: rayon::ThreadPool,
        background: rayon::ThreadPool,
        config: TasksConfig,
    },
}

impl std::fmt::Debug for Tasks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tasks")
            .field("frame_threads", &self.frame_threads())
            .field("background_threads", &self.background_threads())
            .finish()
    }
}

impl Tasks {
    /// No threads: every job runs on the caller's thread.
    pub fn inline() -> Self {
        Self {
            inner: Inner::Inline,
        }
    }

    /// Starts the two pools. On wasm32, which has no threads here, this is
    /// [`inline`](Self::inline).
    pub fn new(config: TasksConfig) -> Result<Self, TasksError> {
        #[cfg(target_arch = "wasm32")]
        {
            let _ = config;
            Ok(Self::inline())
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            use crate::platform::{set_current_thread_priority, Priority};
            let config = TasksConfig {
                frame_threads: config.frame_threads.max(1),
                background_threads: config.background_threads.max(1),
            };
            let frame = rayon::ThreadPoolBuilder::new()
                .num_threads(config.frame_threads)
                .thread_name(|i| format!("ss-frame-{i}"))
                .start_handler(|_| set_current_thread_priority(Priority::Frame))
                .build()
                .map_err(|e| TasksError(e.to_string()))?;
            let background = rayon::ThreadPoolBuilder::new()
                .num_threads(config.background_threads)
                .thread_name(|i| format!("ss-background-{i}"))
                .start_handler(|_| set_current_thread_priority(Priority::Background))
                .build()
                .map_err(|e| TasksError(e.to_string()))?;
            Ok(Self {
                inner: Inner::Pools {
                    frame,
                    background,
                    config,
                },
            })
        }
    }

    /// Whether jobs run on the caller's thread.
    pub fn is_inline(&self) -> bool {
        matches!(self.inner, Inner::Inline)
    }

    /// Frame-pool threads; 0 inline.
    pub fn frame_threads(&self) -> usize {
        match &self.inner {
            Inner::Inline => 0,
            #[cfg(not(target_arch = "wasm32"))]
            Inner::Pools { config, .. } => config.frame_threads,
        }
    }

    /// Background-pool threads; 0 inline.
    pub fn background_threads(&self) -> usize {
        match &self.inner {
            Inner::Inline => 0,
            #[cfg(not(target_arch = "wasm32"))]
            Inner::Pools { config, .. } => config.background_threads,
        }
    }

    /// Runs `body` on this thread with a [`Scope`] whose jobs run on the frame
    /// pool, and returns once every job has finished. Jobs may borrow anything
    /// that outlives the call. A job's panic reaches the caller.
    pub fn scope<'scope, R>(&self, body: impl FnOnce(&Scope<'_, 'scope>) -> R) -> R {
        match &self.inner {
            Inner::Inline => body(&Scope {
                inner: ScopeInner::Inline(std::marker::PhantomData),
            }),
            #[cfg(not(target_arch = "wasm32"))]
            Inner::Pools { frame, .. } => frame.in_place_scope(|s| {
                body(&Scope {
                    inner: ScopeInner::Pool(s),
                })
            }),
        }
    }

    /// Calls `job(i, chunk)` for every `chunk_len`-item chunk of `items` (the
    /// last may be shorter), across the frame pool, and returns when all are
    /// done. Chunk `i` always holds items `i * chunk_len ..`, whatever the
    /// number of threads.
    ///
    /// # Panics
    ///
    /// If `chunk_len` is 0, or a job panics.
    pub fn for_each_chunk_mut<T, F>(&self, items: &mut [T], chunk_len: usize, job: F)
    where
        T: Send,
        F: Fn(usize, &mut [T]) + Sync + Send,
    {
        assert!(chunk_len > 0, "chunk_len must be at least 1");
        match &self.inner {
            Inner::Inline => items
                .chunks_mut(chunk_len)
                .enumerate()
                .for_each(|(i, c)| job(i, c)),
            #[cfg(not(target_arch = "wasm32"))]
            Inner::Pools { frame, .. } => {
                use rayon::prelude::*;
                frame.install(|| {
                    items
                        .par_chunks_mut(chunk_len)
                        .enumerate()
                        .for_each(|(i, c)| job(i, c));
                });
            }
        }
    }

    /// Calls `job(i, chunk)` for every `chunk_len`-item chunk of `items` across
    /// the frame pool, and returns the results **in chunk order**.
    ///
    /// # Panics
    ///
    /// If `chunk_len` is 0, or a job panics.
    pub fn map_chunks<T, R, F>(&self, items: &[T], chunk_len: usize, job: F) -> Vec<R>
    where
        T: Sync,
        R: Send,
        F: Fn(usize, &[T]) -> R + Sync + Send,
    {
        assert!(chunk_len > 0, "chunk_len must be at least 1");
        match &self.inner {
            Inner::Inline => items
                .chunks(chunk_len)
                .enumerate()
                .map(|(i, c)| job(i, c))
                .collect(),
            #[cfg(not(target_arch = "wasm32"))]
            Inner::Pools { frame, .. } => {
                use rayon::prelude::*;
                frame.install(|| {
                    items
                        .par_chunks(chunk_len)
                        .enumerate()
                        .map(|(i, c)| job(i, c))
                        .collect()
                })
            }
        }
    }

    /// Runs `job` on the background pool and returns its result as a
    /// [`Pending`] at once. Inline, the job runs before `spawn` returns.
    ///
    /// The job is skipped (the result is [`TaskError::Cancelled`]) if the
    /// `Pending` was cancelled or dropped before it started. A long job checks
    /// [`Job::is_cancelled`] and returns early. A panic becomes
    /// [`TaskError::Panicked`]. In a trace, the job is a span called `name`.
    pub fn spawn<T, F>(&self, name: &'static str, job: F) -> Pending<T>
    where
        T: Send + 'static,
        F: FnOnce(&Job<'_, T>) -> Result<T, TaskError> + Send + 'static,
    {
        let (pending, completer) = pending();
        let run = move || run_job(name, completer, job);
        match &self.inner {
            Inner::Inline => run(),
            #[cfg(not(target_arch = "wasm32"))]
            Inner::Pools { background, .. } => background.spawn(run),
        }
        pending
    }
}

fn run_job<T, F>(name: &'static str, completer: Completer<T>, job: F)
where
    F: FnOnce(&Job<'_, T>) -> Result<T, TaskError>,
{
    let _span = stickshift_perf::trace::span(name);
    if completer.is_cancelled() {
        completer.fail(TaskError::Cancelled);
        return;
    }
    let outcome = panic::catch_unwind(AssertUnwindSafe(|| {
        job(&Job {
            completer: &completer,
        })
    }));
    match outcome {
        Ok(result) => completer.finish(result),
        Err(payload) => completer.fail(TaskError::Panicked(panic_message(payload.as_ref()))),
    }
}

fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_owned()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "a panic without a message".to_owned()
    }
}

/// What a background job can ask about itself.
pub struct Job<'a, T> {
    completer: &'a Completer<T>,
}

impl<T> Job<'_, T> {
    /// Whether the job's [`Pending`] was cancelled or dropped: nobody wants the
    /// result any more.
    pub fn is_cancelled(&self) -> bool {
        self.completer.is_cancelled()
    }
}

/// Jobs that must finish before [`Tasks::scope`] returns.
pub struct Scope<'a, 'scope> {
    inner: ScopeInner<'a, 'scope>,
}

/// Holds an inline scope's lifetimes: invariant in `'scope`, as rayon's scope is.
type InlineScope<'a, 'scope> = std::marker::PhantomData<(&'a (), fn(&'scope ()) -> &'scope ())>;

enum ScopeInner<'a, 'scope> {
    Inline(InlineScope<'a, 'scope>),
    #[cfg(not(target_arch = "wasm32"))]
    Pool(&'a rayon::Scope<'scope>),
}

impl<'scope> Scope<'_, 'scope> {
    /// Runs `job` on the frame pool (inline: now, on this thread). It may
    /// borrow anything that outlives the scope.
    pub fn spawn(&self, job: impl FnOnce() + Send + 'scope) {
        match &self.inner {
            ScopeInner::Inline(_) => job(),
            #[cfg(not(target_arch = "wasm32"))]
            ScopeInner::Pool(s) => s.spawn(move |_| job()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pending::TaskState;
    use std::collections::HashSet;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Barrier, Mutex};
    use std::thread;
    use std::time::Duration;

    fn both() -> [Tasks; 2] {
        [
            Tasks::inline(),
            Tasks::new(TasksConfig {
                frame_threads: 4,
                background_threads: 2,
            })
            .unwrap(),
        ]
    }

    #[test]
    fn the_machine_defaults_leave_room_for_the_sim_and_render_threads() {
        let c = TasksConfig::for_this_machine();
        assert!(c.frame_threads >= 1);
        assert!((2..=4).contains(&c.background_threads));
    }

    #[test]
    fn inline_has_no_threads() {
        let t = Tasks::inline();
        assert!(t.is_inline());
        assert_eq!((t.frame_threads(), t.background_threads()), (0, 0));
        let here = thread::current().id();
        t.scope(|s| s.spawn(|| assert_eq!(thread::current().id(), here)));
        let p = t.spawn("job", move |_| Ok(thread::current().id()));
        assert_eq!(p.wait(), Ok(here));
    }

    #[test]
    fn scoped_jobs_borrow_and_all_finish_before_scope_returns() {
        for t in both() {
            let mut slots = vec![0u64; 64];
            t.scope(|s| {
                for (i, slot) in slots.iter_mut().enumerate() {
                    s.spawn(move || *slot = (i as u64) * 3);
                }
            });
            assert!(slots.iter().enumerate().all(|(i, &v)| v == i as u64 * 3));
        }
    }

    #[test]
    fn the_frame_pool_runs_jobs_on_its_own_named_threads() {
        let t = Tasks::new(TasksConfig {
            frame_threads: 3,
            background_threads: 1,
        })
        .unwrap();
        let names = Mutex::new(HashSet::new());
        // Every job waits for the others, so they must be on three threads.
        let barrier = Barrier::new(3);
        t.scope(|s| {
            for _ in 0..3 {
                s.spawn(|| {
                    barrier.wait();
                    let name = thread::current().name().unwrap_or("").to_owned();
                    names.lock().unwrap().insert(name);
                });
            }
        });
        let names = names.into_inner().unwrap();
        assert_eq!(names.len(), 3, "{names:?}");
        assert!(
            names.iter().all(|n| n.starts_with("ss-frame-")),
            "{names:?}"
        );
    }

    #[test]
    fn chunks_are_fixed_by_index_whatever_the_threads() {
        for t in both() {
            let mut items: Vec<u32> = (0..1000).collect();
            t.for_each_chunk_mut(&mut items, 64, |i, chunk| {
                for v in chunk {
                    *v = *v * 2 + i as u32;
                }
            });
            let expected: Vec<u32> = (0..1000).map(|v| v * 2 + v / 64).collect();
            assert_eq!(items, expected);
        }
    }

    #[test]
    fn map_chunks_returns_results_in_chunk_order() {
        let items: Vec<f64> = (0..10_000).map(|i| (i as f64).sin()).collect();
        let [inline, pools] = both();
        let sums = |t: &Tasks| t.map_chunks(&items, 128, |_, c| c.iter().sum::<f64>());
        let (a, b) = (sums(&inline), sums(&pools));
        assert_eq!(a.len(), 79);
        // Bit for bit: the same partial sums, combined in the same order.
        let total = |v: &[f64]| v.iter().fold(0.0, |acc, x| acc + x);
        assert_eq!(a, b);
        assert_eq!(total(&a).to_bits(), total(&b).to_bits());
    }

    #[test]
    #[should_panic(expected = "chunk_len must be at least 1")]
    fn a_zero_chunk_is_refused() {
        Tasks::inline().for_each_chunk_mut(&mut [1, 2, 3], 0, |_, _| {});
    }

    #[test]
    fn a_background_job_runs_off_the_callers_thread() {
        let t = Tasks::new(TasksConfig {
            frame_threads: 1,
            background_threads: 2,
        })
        .unwrap();
        let here = thread::current().id();
        let p = t.spawn("where", |_| {
            Ok((
                thread::current().id(),
                thread::current().name().map(str::to_owned),
            ))
        });
        let (id, name) = p.wait().unwrap();
        assert_ne!(id, here);
        assert!(name.unwrap().starts_with("ss-background-"));
    }

    #[test]
    fn a_failing_or_panicking_job_reports_why() {
        for t in both() {
            let failed = t.spawn("fail", |_| -> Result<(), _> {
                Err(TaskError::Failed("bad header".into()))
            });
            assert_eq!(failed.wait(), Err(TaskError::Failed("bad header".into())));
            let panicked = t.spawn("panic", |_| -> Result<(), _> { panic!("boom") });
            assert_eq!(panicked.wait(), Err(TaskError::Panicked("boom".into())));
        }
    }

    #[test]
    fn a_job_cancelled_before_it_starts_never_runs() {
        let t = Tasks::new(TasksConfig {
            frame_threads: 1,
            background_threads: 1,
        })
        .unwrap();
        // Hold the only background thread so the next job queues behind it.
        let (release, hold) = std::sync::mpsc::channel::<()>();
        let blocker = t.spawn("hold", move |_| {
            hold.recv().unwrap();
            Ok(())
        });
        let ran = Arc::new(AtomicUsize::new(0));
        let queued = t.spawn("queued", {
            let ran = Arc::clone(&ran);
            move |_| {
                ran.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
        });
        queued.cancel();
        release.send(()).unwrap();
        assert_eq!(blocker.wait(), Ok(()));
        assert_eq!(queued.wait(), Err(TaskError::Cancelled));
        assert_eq!(ran.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn a_running_job_sees_its_cancellation() {
        let t = Tasks::new(TasksConfig {
            frame_threads: 1,
            background_threads: 1,
        })
        .unwrap();
        let (started_tx, started) = std::sync::mpsc::channel::<()>();
        let p = t.spawn("long", move |job: &Job<'_, ()>| {
            started_tx.send(()).unwrap();
            while !job.is_cancelled() {
                thread::sleep(Duration::from_millis(1));
            }
            Err(TaskError::Cancelled)
        });
        started.recv().unwrap();
        assert_eq!(p.state(), TaskState::Pending);
        p.cancel();
        assert_eq!(p.wait(), Err(TaskError::Cancelled));
    }
}
