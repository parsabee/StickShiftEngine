// Copyright (c) 2026 Parsa Bagheri
//
// This software is released under the Apache-2.0 License.

//! The Stick Shift Engine performance tool.
//!
//! `stickshift-bench run` runs fixed [scenarios](scenario) through the engine
//! loop on an offscreen Metal target and writes every measured frame to a
//! [results file](results). `stickshift-bench compare` sets two sets of results
//! files side by side and writes a Markdown report for a pull request, with a
//! confidence interval and a verdict for every metric ([`stats`], [`compare`]).
//! See `docs/BENCHMARKS.md` for how to use it to measure a change.

#![deny(missing_docs)]

pub mod compare;
pub mod env;
pub mod harness;
pub mod results;
pub mod scenario;
pub mod stats;
