// Copyright (c) 2026 Parsa Bagheri
//
// This software is released under the Apache-2.0 License.

//! The engine's threading foundations: worker pools, results that arrive
//! later, and handles any thread can use. See
//! [docs/THREADS_AND_C_API.md](https://github.com/parsabee/StickShiftEngine/blob/main/docs/THREADS_AND_C_API.md)
//! for the design these serve.
//!
//! - [`Tasks`]: a frame pool for work the current frame waits for, a
//!   background pool for work that may take longer, or neither (inline, as in
//!   the browser). Chunked loops split work by index, so a parallel run gives
//!   the same results as an inline one.
//! - [`Pending<T>`]: a result that arrives later. Poll it, await it, give it a
//!   callback, or wait for it.
//! - [`HandleTable`] and [`Handle`]: 64-bit generational handles whose state
//!   (pending, ready, failed) any thread can check without a lock, and that
//!   are never reissued.
//! - [`set_current_thread_priority`]: tell the scheduler what a thread the
//!   engine starts itself is for, as the pools do for theirs.
//!
//! The video writer's thread is the first user; the steps after this one move
//! more work onto them.

#![deny(missing_docs)]

pub mod handles;
pub mod pending;
mod platform;
pub mod pools;

pub use handles::{ContextTag, Handle, HandleError, HandleState, HandleTable, Kind, Slots};
pub use pending::{pending, Completer, Pending, TaskError, TaskState};
pub use platform::{set_current_thread_priority, Priority};
pub use pools::{Job, Scope, Tasks, TasksConfig, TasksError};
