// Copyright (c) 2026 Parsa Bagheri
//
// This software is released under the Apache-2.0 License.

//! The results file: what one `run` measured, every frame of it.
//!
//! A run writes one JSON file. It keeps every measured frame, not a summary, so a
//! later `compare` (or a later version of the tool) can compute any statistic from
//! it. Metrics and counters are named columns, so a new one is a new name, not a
//! new schema.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::env::Environment;

/// The results file format. Bumped only when an old file can no longer be read.
pub const SCHEMA: u32 = 1;

/// Everything one `run` wrote.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunFile {
    /// [`SCHEMA`] when written.
    pub schema: u32,
    /// The machine and the build the run measured.
    pub env: Environment,
    /// How the run was configured.
    pub config: RunConfig,
    /// One entry per scenario run, in run order.
    pub scenarios: Vec<ScenarioResult>,
}

/// How a run was configured.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunConfig {
    /// Frames run and discarded before measuring, each round.
    pub warmup: u32,
    /// Frames measured each round.
    pub frames: u32,
    /// Rounds of every scenario, interleaved: round 1 of each, then round 2, ….
    pub rounds: u32,
    /// The offscreen target's size in pixels.
    pub width: u32,
    /// The offscreen target's height in pixels.
    pub height: u32,
    /// A busy-wait added to every fixed update, in microseconds: a planted
    /// slowdown, for checking that `compare` finds one. 0 in a real run.
    pub spin_us: u32,
    /// Whether the run recorded a trace (`--trace`), which adds a little time to
    /// every span. Files from before traces read as `false`.
    #[serde(default)]
    pub traced: bool,
}

/// One scenario's rounds.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScenarioResult {
    /// The scenario's name.
    pub name: String,
    /// The scenario's version: bumped whenever its workload changes, so `compare`
    /// never sets two different workloads side by side.
    pub version: u32,
    /// Every round of it this run made.
    pub rounds: Vec<Round>,
}

/// One round of a scenario: a fresh engine loop, a warm-up, then the measured frames.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Round {
    /// Per-frame times in milliseconds, by metric name (see [`Metric`]). The GPU
    /// column can be shorter than the others: a frame whose GPU time the
    /// renderer no longer kept is left out, never filled in.
    pub metrics: BTreeMap<String, Vec<f64>>,
    /// Per-frame counts by name: draws, lights, entities, physics bodies…. They
    /// describe the workload, so `compare` can tell "the same work done faster"
    /// from "less work".
    pub counters: BTreeMap<String, Vec<f64>>,
    /// The system's thermal state when the round started and ended.
    pub thermal: [ThermalState; 2],
}

/// A metric the harness times each frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Metric {
    /// The whole frame on the CPU: the engine loop (`drive_frame`) and the submit.
    Frame,
    /// The game's fixed updates, every step of the frame together.
    Update,
    /// The physics steps after them.
    Physics,
    /// Opening the frame: waiting for a free frame slot, then the target.
    Begin,
    /// The game's render: recording the frame's draws, lights and overlay.
    Record,
    /// Encoding and committing the frame to the GPU.
    Submit,
    /// The GPU executing the frame.
    Gpu,
}

impl Metric {
    /// Every metric, in the order reports list them.
    pub const ALL: [Self; 7] = [
        Self::Frame,
        Self::Update,
        Self::Physics,
        Self::Begin,
        Self::Record,
        Self::Submit,
        Self::Gpu,
    ];

    /// The metric's column name in a results file.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Frame => "frame",
            Self::Update => "update",
            Self::Physics => "physics",
            Self::Begin => "begin",
            Self::Record => "record",
            Self::Submit => "submit",
            Self::Gpu => "gpu",
        }
    }
}

/// `NSProcessInfo`'s thermal state. Anything above nominal means the system may
/// be slowing itself down, and a round run that way is not comparable.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThermalState {
    /// No thermal pressure.
    #[default]
    Nominal,
    /// Slightly elevated: fans may run.
    Fair,
    /// High: performance is being reduced.
    Serious,
    /// Critical: performance is heavily reduced.
    Critical,
    /// Not known (not macOS, or an unexpected value).
    Unknown,
}

impl RunFile {
    /// Read a results file.
    ///
    /// # Errors
    /// The file cannot be read, is not a results file, or was written by a newer
    /// tool with a different [`SCHEMA`].
    pub fn read(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("{}: cannot read: {e}", path.display()))?;
        let file: Self = serde_json::from_str(&text)
            .map_err(|e| format!("{}: not a results file: {e}", path.display()))?;
        if file.schema != SCHEMA {
            return Err(format!(
                "{}: results schema {} (this tool reads {SCHEMA})",
                path.display(),
                file.schema
            ));
        }
        Ok(file)
    }

    /// Write the results file, creating its directory if needed.
    ///
    /// # Errors
    /// The file or its directory cannot be written.
    pub fn write(&self, path: &Path) -> Result<(), String> {
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir)
                .map_err(|e| format!("{}: cannot create: {e}", dir.display()))?;
        }
        let text = serde_json::to_string(self).map_err(|e| e.to_string())?;
        std::fs::write(path, text).map_err(|e| format!("{}: cannot write: {e}", path.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metric_names_are_distinct() {
        let mut names: Vec<_> = Metric::ALL.iter().map(|m| m.name()).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), Metric::ALL.len());
    }

    #[test]
    fn a_results_file_reads_back_as_written() {
        let mut round = Round::default();
        round.metrics.insert("frame".into(), vec![1.0, 2.5]);
        round.counters.insert("draws".into(), vec![10.0, 10.0]);
        round.thermal = [ThermalState::Nominal, ThermalState::Fair];
        let file = RunFile {
            schema: SCHEMA,
            env: Environment::default(),
            config: RunConfig {
                warmup: 1,
                frames: 2,
                rounds: 1,
                width: 64,
                height: 32,
                spin_us: 0,
                traced: true,
            },
            scenarios: vec![ScenarioResult {
                name: "s".into(),
                version: 3,
                rounds: vec![round],
            }],
        };
        let dir = std::env::temp_dir().join(format!("stickshift-bench-{}", std::process::id()));
        let path = dir.join("nested").join("run.json");
        file.write(&path).unwrap();
        let back = RunFile::read(&path).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(back.scenarios[0].version, 3);
        assert_eq!(back.scenarios[0].rounds[0].metrics["frame"], vec![1.0, 2.5]);
        assert_eq!(back.scenarios[0].rounds[0].thermal[1], ThermalState::Fair);
        assert!(back.config.traced);
    }

    #[test]
    fn a_file_from_before_traces_reads_as_untraced() {
        let config: RunConfig = serde_json::from_str(
            r#"{"warmup":60,"frames":300,"rounds":5,"width":1920,"height":1080,"spin_us":0}"#,
        )
        .unwrap();
        assert!(!config.traced);
    }

    #[test]
    fn another_schema_is_refused() {
        let dir = std::env::temp_dir().join(format!("stickshift-bench-s-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("old.json");
        let env = serde_json::to_string(&Environment::default()).unwrap();
        std::fs::write(
            &path,
            format!(
                r#"{{"schema":0,"env":{env},"config":{{"warmup":0,"frames":0,"rounds":0,"width":0,"height":0,"spin_us":0}},"scenarios":[]}}"#
            ),
        )
        .unwrap();
        let err = RunFile::read(&path).unwrap_err();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(err.contains("schema 0"), "{err}");
    }
}
