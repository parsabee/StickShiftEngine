// Copyright (c) 2026 Parsa Bagheri
//
// This software is released under the Apache-2.0 License.

//! The environment a run measured: the machine, its state, and the build.
//!
//! Two runs compare fairly only on the same machine in the same state, from
//! clean, optimized builds. `compare` reads these fields to warn when they
//! differ.

use std::process::Command;

use serde::{Deserialize, Serialize};

use crate::results::ThermalState;

/// The machine and the build a run measured.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Environment {
    /// The commit the tool was built from, or empty if not in a git checkout.
    pub commit: String,
    /// Whether that checkout had uncommitted changes to tracked files.
    pub dirty: bool,
    /// `release` or `debug`. Debug timings mean nothing.
    pub profile: String,
    /// The Metal device the frames rendered on.
    pub gpu: String,
    /// The Mac's model identifier (`hw.model`).
    pub model: String,
    /// The processor (`machdep.cpu.brand_string`).
    pub cpu: String,
    /// Performance cores.
    pub performance_cores: u32,
    /// Efficiency cores.
    pub efficiency_cores: u32,
    /// Memory in GiB.
    pub memory_gib: f64,
    /// macOS version and build, such as `26.6.2 (25G1234)`.
    pub os: String,
    /// `AC Power` or `Battery Power`, from `pmset`.
    pub power: String,
    /// Whether Low Power Mode was on.
    pub low_power_mode: bool,
    /// The one-minute load average when the run started: other work on the
    /// machine competing with it.
    pub load_average: f64,
    /// The thermal state when the run started.
    pub thermal_start: ThermalState,
    /// The thermal state when it ended.
    pub thermal_end: ThermalState,
    /// When the run started, in seconds since the Unix epoch.
    pub started_at: u64,
}

impl Environment {
    /// Read the environment now. `gpu` is the device the renderer reports.
    #[must_use]
    pub fn capture(gpu: String) -> Self {
        let (commit, dirty) = git_state();
        Self {
            commit,
            dirty,
            profile: if cfg!(debug_assertions) {
                "debug"
            } else {
                "release"
            }
            .into(),
            gpu,
            model: sysctl("hw.model"),
            cpu: sysctl("machdep.cpu.brand_string"),
            performance_cores: sysctl("hw.perflevel0.physicalcpu").parse().unwrap_or(0),
            efficiency_cores: sysctl("hw.perflevel1.physicalcpu").parse().unwrap_or(0),
            memory_gib: sysctl("hw.memsize")
                .parse::<f64>()
                .map_or(0.0, |b| b / 1_073_741_824.0),
            os: format!(
                "{} ({})",
                sysctl("kern.osproductversion"),
                sysctl("kern.osversion")
            ),
            power: power_source(),
            low_power_mode: low_power_mode(),
            load_average: load_average(),
            thermal_start: thermal_state(),
            thermal_end: ThermalState::Unknown,
            started_at: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs()),
        }
    }

    /// The commit, shortened, with `-dirty` if it had changes.
    #[must_use]
    pub fn short_commit(&self) -> String {
        let short: String = self.commit.chars().take(7).collect();
        let short = if short.is_empty() {
            "unknown".into()
        } else {
            short
        };
        if self.dirty {
            format!("{short}-dirty")
        } else {
            short
        }
    }

    /// One line naming the machine and its state.
    #[must_use]
    pub fn machine_line(&self) -> String {
        format!(
            "{} · {} ({}P + {}E) · {:.0} GB · macOS {} · {}{}",
            self.model,
            self.cpu,
            self.performance_cores,
            self.efficiency_cores,
            self.memory_gib,
            self.os,
            self.power,
            if self.low_power_mode {
                " · Low Power Mode"
            } else {
                ""
            },
        )
    }
}

/// The checkout this binary was built from: its commit and whether tracked files
/// had changes. Asked of git at run time, in the crate's own directory.
fn git_state() -> (String, bool) {
    let dir = env!("CARGO_MANIFEST_DIR");
    let commit = Command::new("git")
        .args(["-C", dir, "rev-parse", "HEAD"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .unwrap_or_default();
    let dirty = Command::new("git")
        .args(["-C", dir, "status", "--porcelain", "--untracked-files=no"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .is_some_and(|o| !o.stdout.is_empty());
    (commit, dirty)
}

/// A `sysctl` value as text, or empty.
fn sysctl(name: &str) -> String {
    Command::new("sysctl")
        .args(["-n", name])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .unwrap_or_default()
}

/// What the Mac is drawing power from, as `pmset -g ps` names it.
fn power_source() -> String {
    let out = Command::new("pmset")
        .args(["-g", "ps"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
    // "Now drawing from 'AC Power'"
    out.split('\'').nth(1).unwrap_or("unknown").to_owned()
}

/// The one-minute load average (`vm.loadavg` reads `{ 1.23 1.10 0.98 }`).
fn load_average() -> f64 {
    sysctl("vm.loadavg")
        .trim_matches(|c| c == '{' || c == '}' || c == ' ')
        .split_whitespace()
        .next()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0.0)
}

/// The system's thermal state now.
#[must_use]
pub fn thermal_state() -> ThermalState {
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    // SAFETY: `+[NSProcessInfo processInfo]` returns the shared, never-nil
    // process info object, and `thermalState` is a plain `NSInteger` property of
    // it, available since macOS 10.10.
    let state: isize = unsafe {
        let info: *mut AnyObject = msg_send![class!(NSProcessInfo), processInfo];
        msg_send![info, thermalState]
    };
    match state {
        0 => ThermalState::Nominal,
        1 => ThermalState::Fair,
        2 => ThermalState::Serious,
        3 => ThermalState::Critical,
        _ => ThermalState::Unknown,
    }
}

/// Whether Low Power Mode is on.
fn low_power_mode() -> bool {
    use objc2::runtime::{AnyObject, Bool};
    use objc2::{class, msg_send};
    // SAFETY: as in `thermal_state`; `isLowPowerModeEnabled` is a `BOOL`
    // property, available on macOS since 12.
    unsafe {
        let info: *mut AnyObject = msg_send![class!(NSProcessInfo), processInfo];
        let on: Bool = msg_send![info, isLowPowerModeEnabled];
        on.as_bool()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_environment_names_this_machine() {
        let env = Environment::capture("test GPU".into());
        assert!(!env.model.is_empty());
        assert!(!env.cpu.is_empty());
        assert!(env.performance_cores > 0);
        assert!(env.memory_gib > 1.0);
        assert!(
            env.os.starts_with(|c: char| c.is_ascii_digit()),
            "{}",
            env.os
        );
        assert_ne!(env.thermal_start, ThermalState::Unknown);
        assert!(env.started_at > 1_700_000_000);
    }

    #[test]
    fn a_short_commit_says_when_it_was_dirty() {
        let mut env = Environment {
            commit: "0123456789abcdef".into(),
            ..Environment::default()
        };
        assert_eq!(env.short_commit(), "0123456");
        env.dirty = true;
        assert_eq!(env.short_commit(), "0123456-dirty");
        env.commit.clear();
        assert_eq!(env.short_commit(), "unknown-dirty");
    }
}
