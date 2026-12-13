// Copyright (c) 2026 Parsa Bagheri
//
// This software is released under the Apache-2.0 License.

//! Spans on every thread, written as a trace that
//! [Perfetto](https://ui.perfetto.dev) opens.
//!
//! ```
//! use stickshift_perf::trace;
//!
//! trace::start();
//! {
//!     let _frame = trace::span("frame");
//!     let _update = trace::span("update"); // nested inside "frame"
//! }
//! let recorded = trace::stop();
//! assert_eq!(recorded.span_count(), 2);
//! let json = recorded.to_chrome_json(); // open it in ui.perfetto.dev
//! # assert!(json.contains("\"update\""));
//! ```
//!
//! A span covers the time from [`span`] until its guard drops, on the thread
//! that made it. While tracing is off, which is the usual case, a span costs one
//! relaxed atomic load and records nothing. While it is on, each thread appends
//! to a buffer of its own; [`stop`] gathers them all.
//!
//! Tracing is process-wide: one trace at a time.

use std::cell::OnceCell;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

#[cfg(not(target_arch = "wasm32"))]
use std::time::Instant;
#[cfg(target_arch = "wasm32")]
use web_time::Instant;

static ENABLED: AtomicBool = AtomicBool::new(false);
static NEXT_THREAD: AtomicU32 = AtomicU32::new(1);
static THREADS: Mutex<Vec<Arc<ThreadBuffer>>> = Mutex::new(Vec::new());

fn origin() -> Instant {
    static ORIGIN: OnceLock<Instant> = OnceLock::new();
    *ORIGIN.get_or_init(Instant::now)
}

fn now_ns() -> u64 {
    origin().elapsed().as_nanos() as u64
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Clone, Copy)]
struct Event {
    name: &'static str,
    start_ns: u64,
    end_ns: u64,
}

struct ThreadBuffer {
    id: u32,
    name: String,
    events: Mutex<Vec<Event>>,
}

thread_local! {
    static BUFFER: OnceCell<Arc<ThreadBuffer>> = const { OnceCell::new() };
}

fn record(event: Event) {
    BUFFER.with(|cell| {
        let buffer = cell.get_or_init(|| {
            let id = NEXT_THREAD.fetch_add(1, Ordering::Relaxed);
            let thread = std::thread::current();
            let buffer = Arc::new(ThreadBuffer {
                id,
                name: thread
                    .name()
                    .map_or_else(|| format!("thread {id}"), str::to_owned),
                events: Mutex::new(Vec::new()),
            });
            lock(&THREADS).push(Arc::clone(&buffer));
            buffer
        });
        lock(&buffer.events).push(event);
    });
}

/// Starts recording spans, on every thread, discarding any recorded before.
pub fn start() {
    origin();
    for buffer in lock(&THREADS).iter() {
        lock(&buffer.events).clear();
    }
    ENABLED.store(true, Ordering::Release);
}

/// Whether spans are being recorded.
pub fn is_enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

/// Stops recording and returns every span recorded since [`start`] that has
/// ended.
pub fn stop() -> Trace {
    ENABLED.store(false, Ordering::Release);
    let mut threads: Vec<ThreadTrace> = lock(&THREADS)
        .iter()
        .filter_map(|buffer| {
            let mut events = std::mem::take(&mut *lock(&buffer.events));
            if events.is_empty() {
                return None;
            }
            events.sort_by_key(|e| (e.start_ns, std::cmp::Reverse(e.end_ns)));
            Some(ThreadTrace {
                id: buffer.id,
                name: buffer.name.clone(),
                spans: events
                    .into_iter()
                    .map(|e| SpanRecord {
                        name: e.name,
                        start: Duration::from_nanos(e.start_ns),
                        duration: Duration::from_nanos(e.end_ns.saturating_sub(e.start_ns)),
                    })
                    .collect(),
            })
        })
        .collect();
    threads.sort_by_key(|t| t.id);
    Trace { threads }
}

const OFF: u64 = u64::MAX;

/// A span in progress: it ends when dropped. See [`span`].
#[must_use = "a span ends when it is dropped"]
pub struct Span {
    name: &'static str,
    start_ns: u64,
}

/// Starts a span called `name` on this thread. It ends when the returned guard
/// drops.
#[inline]
pub fn span(name: &'static str) -> Span {
    let start_ns = if ENABLED.load(Ordering::Relaxed) {
        now_ns()
    } else {
        OFF
    };
    Span { name, start_ns }
}

impl Drop for Span {
    #[inline]
    fn drop(&mut self) {
        if self.start_ns != OFF {
            record(Event {
                name: self.name,
                start_ns: self.start_ns,
                end_ns: now_ns(),
            });
        }
    }
}

/// The spans one trace recorded, by thread.
#[derive(Debug, Clone, Default)]
pub struct Trace {
    threads: Vec<ThreadTrace>,
}

/// One thread's spans, in the order they started.
#[derive(Debug, Clone)]
pub struct ThreadTrace {
    /// A number for the thread, unique in this process.
    pub id: u32,
    /// The thread's name, or "thread N".
    pub name: String,
    /// Its spans; a span that started earlier, or at the same time and lasted
    /// longer, comes first, so a parent precedes its children.
    pub spans: Vec<SpanRecord>,
}

/// A finished span.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpanRecord {
    /// What it covered.
    pub name: &'static str,
    /// When it started, from the process's first trace.
    pub start: Duration,
    /// How long it lasted.
    pub duration: Duration,
}

impl Trace {
    /// Every thread that recorded a span.
    pub fn threads(&self) -> &[ThreadTrace] {
        &self.threads
    }

    /// Spans, on all threads.
    pub fn span_count(&self) -> usize {
        self.threads.iter().map(|t| t.spans.len()).sum()
    }

    /// The trace in the Chrome trace-event JSON format, which
    /// [Perfetto](https://ui.perfetto.dev) and `chrome://tracing` open: one
    /// complete event per span, in microseconds, and each thread's name.
    pub fn to_chrome_json(&self) -> String {
        let mut out = String::from("{\"displayTimeUnit\":\"ms\",\"traceEvents\":[\n");
        out.push_str(
            "{\"ph\":\"M\",\"pid\":1,\"tid\":0,\"name\":\"process_name\",\"args\":{\"name\":\"Stick Shift Engine\"}}",
        );
        for thread in &self.threads {
            let _ = write!(
                out,
                ",\n{{\"ph\":\"M\",\"pid\":1,\"tid\":{},\"name\":\"thread_name\",\"args\":{{\"name\":{}}}}}",
                thread.id,
                json_string(&thread.name)
            );
            for span in &thread.spans {
                let _ = write!(
                    out,
                    ",\n{{\"ph\":\"X\",\"pid\":1,\"tid\":{},\"name\":{},\"ts\":{:.3},\"dur\":{:.3}}}",
                    thread.id,
                    json_string(span.name),
                    span.start.as_nanos() as f64 / 1000.0,
                    span.duration.as_nanos() as f64 / 1000.0
                );
            }
        }
        out.push_str("\n]}\n");
        out
    }

    /// Writes [`to_chrome_json`](Self::to_chrome_json) to `path`, creating its
    /// directory.
    pub fn write_chrome_json(&self, path: &std::path::Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(path, self.to_chrome_json())
    }
}

fn json_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            c if u32::from(c) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    // Tracing is process-wide; the tests that start it take turns.
    static TURN: Mutex<()> = Mutex::new(());

    #[test]
    fn nothing_is_recorded_while_off() {
        let _turn = lock(&TURN);
        let _ = stop();
        {
            let _s = span("ignored");
        }
        assert!(!is_enabled());
        start();
        assert_eq!(stop().span_count(), 0);
    }

    #[test]
    fn spans_nest_and_each_thread_keeps_its_own() {
        let _turn = lock(&TURN);
        start();
        {
            let _outer = span("outer");
            let _inner = span("inner");
            std::thread::sleep(Duration::from_millis(2));
        }
        std::thread::Builder::new()
            .name("worker".into())
            .spawn(|| {
                let _job = span("job");
            })
            .unwrap()
            .join()
            .unwrap();
        let trace = stop();
        assert_eq!(trace.span_count(), 3);
        let here = trace
            .threads()
            .iter()
            .find(|t| t.spans.iter().any(|s| s.name == "outer"))
            .unwrap();
        let [outer, inner] = [here.spans[0], here.spans[1]];
        assert_eq!((outer.name, inner.name), ("outer", "inner"));
        assert!(inner.start >= outer.start);
        assert!(inner.start + inner.duration <= outer.start + outer.duration);
        assert!(inner.duration >= Duration::from_millis(2));
        let worker = trace.threads().iter().find(|t| t.name == "worker").unwrap();
        assert_ne!(worker.id, here.id);
        assert_eq!(worker.spans[0].name, "job");
    }

    #[test]
    fn a_span_still_open_at_stop_is_not_recorded_and_start_clears() {
        let _turn = lock(&TURN);
        start();
        let open = span("open");
        let trace = stop();
        drop(open); // Ends after stop: it lands in the buffer...
        assert_eq!(trace.span_count(), 0);
        start(); // ...which the next start clears.
        assert_eq!(stop().span_count(), 0);
    }

    #[test]
    fn the_json_is_valid_chrome_trace_format() {
        let _turn = lock(&TURN);
        start();
        {
            let _s = span("quote\" and \\ slash");
        }
        let json = stop().to_chrome_json();
        let parsed: serde_json::Value = serde_json::from_str(&json).expect("valid JSON");
        let events = parsed["traceEvents"].as_array().unwrap();
        let span = events.iter().find(|e| e["ph"] == "X").unwrap();
        assert_eq!(span["name"], "quote\" and \\ slash");
        assert!(span["ts"].as_f64().unwrap() >= 0.0);
        assert!(span["dur"].as_f64().unwrap() >= 0.0);
        assert!(events
            .iter()
            .any(|e| e["ph"] == "M" && e["name"] == "thread_name"));
    }
}
