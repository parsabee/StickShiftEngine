// Copyright (c) 2026 Parsa Bagheri
//
// This software is released under the Apache-2.0 License.

//! `compare`: two sets of runs side by side, as a Markdown report for a pull
//! request.
//!
//! Each side is one or more results files; their rounds are pooled by scenario,
//! so runs alternated between base and head (what `scripts/bench-ab.sh` does)
//! compare as one. Every metric of every scenario both sides ran gets a median,
//! a 95% interval on the change, and a [`Verdict`]. The report also says when
//! the two sides did different *work* (their counters differ), and when the
//! comparison itself is suspect: a debug build, different machines or power
//! states, thermal pressure, a busy machine.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use crate::results::{Metric, Round, RunFile, ThermalState};
use crate::stats::{compare_medians, summarize, verdict, Change, Summary, Thresholds, Verdict};

/// One metric of one scenario, compared.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    /// The scenario.
    pub scenario: String,
    /// The metric.
    pub metric: Metric,
    /// Base's frames.
    pub base: Summary,
    /// Head's frames.
    pub head: Summary,
    /// The change in the median, and its interval.
    pub change: Change,
    /// What it comes to.
    pub verdict: Verdict,
}

/// A counter whose median differs between the sides: the work changed.
#[derive(Debug, Clone, PartialEq)]
pub struct WorkloadChange {
    /// The scenario.
    pub scenario: String,
    /// The counter.
    pub counter: String,
    /// Base's median.
    pub base: f64,
    /// Head's median.
    pub head: f64,
}

/// Everything a comparison found.
#[derive(Debug, Clone, Default)]
pub struct Comparison {
    /// One row per scenario and metric both sides have.
    pub rows: Vec<Row>,
    /// Counters that differ.
    pub workload: Vec<WorkloadChange>,
    /// Scenarios not compared, and why.
    pub skipped: Vec<(String, String)>,
    /// Reasons to doubt the comparison.
    pub warnings: Vec<String>,
}

impl Comparison {
    /// The verdicts, counted, for the report's first line.
    #[must_use]
    pub fn count(&self, v: Verdict) -> usize {
        self.rows.iter().filter(|r| r.verdict == v).count()
    }
}

/// A side's rounds for one scenario, gathered from every file.
struct Gathered<'a> {
    version: u32,
    rounds: Vec<&'a Round>,
}

fn gather(files: &[RunFile]) -> (Vec<String>, BTreeMap<String, Gathered<'_>>) {
    let mut order = Vec::new();
    let mut by_name: BTreeMap<String, Gathered<'_>> = BTreeMap::new();
    for file in files {
        for scenario in &file.scenarios {
            let entry = by_name.entry(scenario.name.clone()).or_insert_with(|| {
                order.push(scenario.name.clone());
                Gathered {
                    version: scenario.version,
                    rounds: Vec::new(),
                }
            });
            if entry.version == scenario.version {
                entry.rounds.extend(&scenario.rounds);
            } else {
                // Two versions of one scenario on the same side: keep the first
                // and say so through the version check below.
                entry.version = u32::MAX;
            }
        }
    }
    (order, by_name)
}

/// A stable seed per scenario and metric (FNV-1a), so a report never changes
/// between two reads of the same files.
fn seed(scenario: &str, metric: &str) -> u64 {
    let mut hash = 0xCBF2_9CE4_8422_2325u64;
    for byte in scenario.bytes().chain([0]).chain(metric.bytes()) {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01B3);
    }
    hash
}

/// Compare `head` against `base`.
#[must_use]
pub fn compare(base: &[RunFile], head: &[RunFile], t: Thresholds) -> Comparison {
    let mut out = Comparison {
        warnings: environment_warnings(base, head),
        ..Comparison::default()
    };
    let (base_order, base_by) = gather(base);
    let (head_order, head_by) = gather(head);

    let mut names = head_order.clone();
    names.extend(base_order.into_iter().filter(|n| !head_by.contains_key(n)));
    for name in names {
        let (Some(b), Some(h)) = (base_by.get(&name), head_by.get(&name)) else {
            let side = if base_by.contains_key(&name) {
                "base"
            } else {
                "head"
            };
            out.skipped.push((name, format!("only {side} ran it")));
            continue;
        };
        if b.version == u32::MAX || h.version == u32::MAX {
            out.skipped
                .push((name, "one side mixes versions of it".into()));
            continue;
        }
        if b.version != h.version {
            out.skipped.push((
                name,
                format!(
                    "its workload changed (version {} → {})",
                    b.version, h.version
                ),
            ));
            continue;
        }
        for metric in Metric::ALL {
            let column = |rounds: &[&Round]| -> Vec<Vec<f64>> {
                rounds
                    .iter()
                    .filter_map(|r| r.metrics.get(metric.name()).cloned())
                    .filter(|c| !c.is_empty())
                    .collect()
            };
            let (bc, hc) = (column(&b.rounds), column(&h.rounds));
            let bs: Vec<&[f64]> = bc.iter().map(Vec::as_slice).collect();
            let hs: Vec<&[f64]> = hc.iter().map(Vec::as_slice).collect();
            let (Some(base_summary), Some(head_summary)) = (summarize(&bs), summarize(&hs)) else {
                continue;
            };
            let Some(change) = compare_medians(&bs, &hs, seed(&name, metric.name())) else {
                continue;
            };
            out.rows.push(Row {
                scenario: name.clone(),
                metric,
                base: base_summary,
                head: head_summary,
                change,
                verdict: verdict(base_summary.median, head_summary.median, change, t),
            });
        }
        out.workload
            .extend(workload_changes(&name, &b.rounds, &h.rounds));
    }
    out
}

/// Counters whose medians differ between the sides.
fn workload_changes(scenario: &str, base: &[&Round], head: &[&Round]) -> Vec<WorkloadChange> {
    let median_of = |rounds: &[&Round], counter: &str| {
        let columns: Vec<&[f64]> = rounds
            .iter()
            .filter_map(|r| r.counters.get(counter).map(Vec::as_slice))
            .collect();
        summarize(&columns).map(|s| s.median)
    };
    let mut names: Vec<&String> = base
        .iter()
        .chain(head)
        .flat_map(|r| r.counters.keys())
        .collect();
    names.sort_unstable();
    names.dedup();
    names
        .into_iter()
        .filter_map(|counter| {
            let (b, h) = (median_of(base, counter)?, median_of(head, counter)?);
            let differs = (b - h).abs() > 1e-9 * b.abs().max(h.abs()).max(1.0);
            differs.then(|| WorkloadChange {
                scenario: scenario.to_owned(),
                counter: counter.clone(),
                base: b,
                head: h,
            })
        })
        .collect()
}

/// Reasons the two sides may not be comparable.
fn environment_warnings(base: &[RunFile], head: &[RunFile]) -> Vec<String> {
    let mut warnings = Vec::new();
    let all: Vec<(&str, &RunFile)> = base
        .iter()
        .map(|f| ("base", f))
        .chain(head.iter().map(|f| ("head", f)))
        .collect();

    for (side, f) in &all {
        if f.env.profile != "release" {
            warnings.push(format!(
                "{side} {} is a {} build: its times mean nothing; build with --release",
                f.env.short_commit(),
                f.env.profile
            ));
        }
        if f.config.spin_us > 0 {
            warnings.push(format!(
                "{side} {} has a planted slowdown of {} µs per update (--spin-us)",
                f.env.short_commit(),
                f.config.spin_us
            ));
        }
        if f.config.traced {
            warnings.push(format!(
                "{side} {} recorded a trace (--trace), which adds a little time to every span",
                f.env.short_commit()
            ));
        }
        if f.env.power != "AC Power" {
            warnings.push(format!(
                "{side} {} ran on {}: plug in, so the system does not trade speed for battery",
                f.env.short_commit(),
                f.env.power
            ));
        }
        if f.env.low_power_mode {
            warnings.push(format!(
                "{side} {} ran in Low Power Mode",
                f.env.short_commit()
            ));
        }
        // Half the performance cores busy, or two whole cores on a small machine.
        let busy = (f64::from(f.env.performance_cores) / 2.0).max(2.0);
        if f.env.load_average > busy {
            warnings.push(format!(
                "{side} {} started with a load average of {:.1}: other work was running",
                f.env.short_commit(),
                f.env.load_average
            ));
        }
    }

    if let Some((_, first)) = all.first() {
        let machine = |f: &RunFile| {
            (
                f.env.model.clone(),
                f.env.cpu.clone(),
                f.env.os.clone(),
                f.env.power.clone(),
            )
        };
        if all.iter().any(|(_, f)| machine(f) != machine(first)) {
            warnings.push(
                "the runs come from different machines, OS versions or power sources: \
                 differences may be the machine's, not the code's"
                    .into(),
            );
        }
        let config = |f: &RunFile| {
            (
                f.config.warmup,
                f.config.frames,
                f.config.width,
                f.config.height,
            )
        };
        if all.iter().any(|(_, f)| config(f) != config(first)) {
            warnings.push("the runs used different warm-ups, frame counts or target sizes".into());
        }
    }

    // One line per distinct warning: every file of a side usually says the same.
    let mut seen = std::collections::HashSet::new();
    warnings.retain(|w| seen.insert(w.clone()));

    let hot: usize = all
        .iter()
        .flat_map(|(_, f)| &f.scenarios)
        .flat_map(|s| &s.rounds)
        .filter(|r| r.thermal.iter().any(|&t| t > ThermalState::Nominal))
        .count();
    if hot > 0 {
        warnings.push(format!(
            "{hot} round(s) ran under thermal pressure: the system may have slowed itself down"
        ));
    }
    warnings
}

fn pct(ratio: f64) -> String {
    format!("{:+.1}%", (ratio - 1.0) * 100.0)
}

/// A row's change and interval cells: in percent, or in milliseconds when the
/// base is too small for a percentage to mean anything (0 → 0.05 ms is not
/// "+100000%"). The verdict goes by the same unit.
fn change_cells(row: &Row, t: Thresholds) -> (String, String) {
    if row.base.median < t.floor_ms {
        (
            format!("{:+.3} ms", row.head.median - row.base.median),
            format!("{:+.3} … {:+.3} ms", row.change.diff_lo, row.change.diff_hi),
        )
    } else {
        (
            pct(row.change.ratio),
            format!("{} … {}", pct(row.change.lo), pct(row.change.hi)),
        )
    }
}

fn ms(value: f64) -> String {
    if value >= 10.0 {
        format!("{value:.1}")
    } else if value >= 1.0 {
        format!("{value:.2}")
    } else {
        format!("{value:.3}")
    }
}

fn rounds_label(files: &[RunFile]) -> String {
    let mut commits: Vec<String> = files.iter().map(|f| f.env.short_commit()).collect();
    commits.dedup();
    let rounds: usize = files
        .iter()
        .map(|f| f.scenarios.first().map_or(0, |s| s.rounds.len()))
        .sum();
    format!(
        "`{}` ({} file{}, {rounds} round{} per scenario)",
        commits.join("`, `"),
        files.len(),
        if files.len() == 1 { "" } else { "s" },
        if rounds == 1 { "" } else { "s" },
    )
}

/// The comparison as a Markdown report.
#[must_use]
pub fn report(base: &[RunFile], head: &[RunFile], c: &Comparison, t: Thresholds) -> String {
    let mut s = String::new();
    let _ = writeln!(s, "## Performance: base vs head\n");
    let _ = writeln!(s, "- **Base:** {}", rounds_label(base));
    let _ = writeln!(s, "- **Head:** {}", rounds_label(head));
    if let Some(f) = head.first().or(base.first()) {
        let _ = writeln!(
            s,
            "- **Machine:** {} · GPU {}",
            f.env.machine_line(),
            f.env.gpu
        );
        let _ = writeln!(
            s,
            "- **Frames:** {} measured after {} warm-up, per round, at {} × {}",
            f.config.frames, f.config.warmup, f.config.width, f.config.height
        );
    }
    let _ = writeln!(
        s,
        "- **Method:** medians of every measured frame; 95% intervals from a \
         hierarchical bootstrap (rounds, then blocks of frames); a change under \
         ±{:.0}% counts as none.\n",
        t.change * 100.0
    );
    let _ = writeln!(
        s,
        "**{} slower · {} faster · {} no change · {} noisy · {} too small to time**\n",
        c.count(Verdict::Slower),
        c.count(Verdict::Faster),
        c.count(Verdict::NoChange),
        c.count(Verdict::Noisy),
        c.count(Verdict::TooSmall),
    );

    if !c.warnings.is_empty() {
        let _ = writeln!(s, "### Warnings\n");
        for w in &c.warnings {
            let _ = writeln!(s, "- {w}");
        }
        let _ = writeln!(s);
    }

    // The headline: the whole frame per scenario, with its tail and the GPU.
    let _ = writeln!(s, "### Frame time\n");
    let _ = writeln!(
        s,
        "| Scenario | Median ms (base → head) | Change | 95% interval | Verdict | p99 ms (base → head) | GPU change |"
    );
    let _ = writeln!(s, "|---|---:|---:|---:|---|---:|---:|");
    for row in c.rows.iter().filter(|r| r.metric == Metric::Frame) {
        let gpu = c
            .rows
            .iter()
            .find(|g| g.scenario == row.scenario && g.metric == Metric::Gpu)
            .map_or("–".into(), |g| {
                format!("{} ({})", change_cells(g, t).0, g.verdict.label())
            });
        let (change, interval) = change_cells(row, t);
        let _ = writeln!(
            s,
            "| {} | {} → {} | {} | {} | {} | {} → {} | {} |",
            row.scenario,
            ms(row.base.median),
            ms(row.head.median),
            change,
            interval,
            row.verdict.label(),
            ms(row.base.p99),
            ms(row.head.p99),
            gpu,
        );
    }

    let _ = writeln!(
        s,
        "\n<details><summary>Every metric (but those too small to time)</summary>\n\n\
         | Scenario | Metric | Median ms (base → head) | Change | 95% interval | Verdict | p95 ms (base → head) |\n\
         |---|---|---:|---:|---:|---|---:|"
    );
    for row in c.rows.iter().filter(|r| r.verdict != Verdict::TooSmall) {
        let (change, interval) = change_cells(row, t);
        let _ = writeln!(
            s,
            "| {} | {} | {} → {} | {} | {} | {} | {} → {} |",
            row.scenario,
            row.metric.name(),
            ms(row.base.median),
            ms(row.head.median),
            change,
            interval,
            row.verdict.label(),
            ms(row.base.p95),
            ms(row.head.p95),
        );
    }
    let _ = writeln!(s, "\n</details>");

    if !c.workload.is_empty() {
        let _ = writeln!(
            s,
            "\n### Workload changes\n\nThese counters differ, so part of any change \
             above is different work, not the same work done faster or slower.\n"
        );
        for w in &c.workload {
            let _ = writeln!(
                s,
                "- {}: `{}` median {} → {}",
                w.scenario, w.counter, w.base, w.head
            );
        }
    }
    if !c.skipped.is_empty() {
        let _ = writeln!(s, "\n### Not compared\n");
        for (name, why) in &c.skipped {
            let _ = writeln!(s, "- {name}: {why}");
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::env::Environment;
    use crate::results::{RunConfig, ScenarioResult, SCHEMA};
    use crate::stats::Rng;

    fn file(commit: &str, scale: f64, draws: f64, seed: u64) -> RunFile {
        let mut rng = Rng::new(seed);
        let mut noisy = |center: f64| -> Vec<f64> {
            (0..200)
                .map(|_| {
                    center
                        * (1.0 + ((rng.next_u64() >> 11) as f64 / (1u64 << 53) as f64 - 0.5) * 0.04)
                })
                .collect()
        };
        let mut rounds = Vec::new();
        for _ in 0..3 {
            let mut round = Round::default();
            for metric in Metric::ALL {
                round
                    .metrics
                    .insert(metric.name().into(), noisy(1.0 * scale));
            }
            round.counters.insert("draws".into(), vec![draws; 200]);
            rounds.push(round);
        }
        RunFile {
            schema: SCHEMA,
            env: Environment {
                commit: commit.into(),
                profile: "release".into(),
                power: "AC Power".into(),
                ..Environment::default()
            },
            config: RunConfig {
                warmup: 10,
                frames: 200,
                rounds: 3,
                width: 64,
                height: 64,
                spin_us: 0,
                traced: false,
            },
            scenarios: vec![ScenarioResult {
                name: "grid".into(),
                version: 1,
                rounds,
            }],
        }
    }

    #[test]
    fn the_same_code_twice_is_no_change() {
        let c = compare(
            &[file("aaaa", 1.0, 100.0, 1)],
            &[file("aaaa", 1.0, 100.0, 2)],
            Thresholds::default(),
        );
        assert_eq!(c.rows.len(), Metric::ALL.len());
        assert!(
            c.rows.iter().all(|r| r.verdict == Verdict::NoChange),
            "{:?}",
            c.rows
        );
        assert!(c.workload.is_empty());
        assert!(c.warnings.is_empty(), "{:?}", c.warnings);
    }

    #[test]
    fn a_slower_head_and_less_work_are_both_reported() {
        let base = [file("aaaa", 1.0, 100.0, 1)];
        let head = [file("bbbb", 1.25, 80.0, 2)];
        let t = Thresholds::default();
        let c = compare(&base, &head, t);
        assert!(c.rows.iter().all(|r| r.verdict == Verdict::Slower));
        assert_eq!(c.workload.len(), 1);
        assert_eq!(c.workload[0].counter, "draws");
        let text = report(&base, &head, &c, t);
        assert!(text.contains("**SLOWER**"), "{text}");
        assert!(text.contains("`draws` median 100 → 80"), "{text}");
        assert!(text.contains("`aaaa`") && text.contains("`bbbb`"), "{text}");
    }

    #[test]
    fn files_on_one_side_pool_their_rounds() {
        let base = [file("aaaa", 1.0, 100.0, 1), file("aaaa", 1.0, 100.0, 3)];
        let head = [file("aaaa", 1.0, 100.0, 2)];
        let c = compare(&base, &head, Thresholds::default());
        let frame = c.rows.iter().find(|r| r.metric == Metric::Frame).unwrap();
        assert_eq!(frame.base.n, 2 * 3 * 200);
        assert_eq!(frame.head.n, 3 * 200);
    }

    #[test]
    fn a_changed_or_missing_scenario_is_skipped_with_a_reason() {
        let base = [file("aaaa", 1.0, 100.0, 1)];
        let mut head = file("bbbb", 1.0, 100.0, 2);
        head.scenarios[0].version = 2;
        let mut extra = head.scenarios[0].clone();
        extra.name = "new".into();
        head.scenarios.push(extra);
        let c = compare(&base, &[head], Thresholds::default());
        assert!(c.rows.is_empty());
        assert_eq!(c.skipped.len(), 2);
        assert!(c
            .skipped
            .iter()
            .any(|(n, why)| n == "grid" && why.contains("1 → 2")));
        assert!(c
            .skipped
            .iter()
            .any(|(n, why)| n == "new" && why.contains("only head")));
    }

    #[test]
    fn suspect_environments_are_warned_about() {
        let base = file("aaaa", 1.0, 100.0, 1);
        let mut head = file("bbbb", 1.0, 100.0, 2);
        head.env.profile = "debug".into();
        head.env.model = "Other1,1".into();
        head.config.spin_us = 200;
        head.config.traced = true;
        head.scenarios[0].rounds[0].thermal = [ThermalState::Nominal, ThermalState::Serious];
        let w = compare(&[base], &[head], Thresholds::default()).warnings;
        assert!(w.iter().any(|w| w.contains("debug build")), "{w:?}");
        assert!(w.iter().any(|w| w.contains("different machines")), "{w:?}");
        assert!(w.iter().any(|w| w.contains("planted slowdown")), "{w:?}");
        assert!(w.iter().any(|w| w.contains("recorded a trace")), "{w:?}");
        assert!(w.iter().any(|w| w.contains("thermal pressure")), "{w:?}");
    }
}
