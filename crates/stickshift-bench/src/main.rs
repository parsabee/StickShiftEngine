// Copyright (c) 2026 Parsa Bagheri
//
// This software is released under the Apache-2.0 License.

//! The `stickshift-bench` command line. See the library docs and
//! `docs/BENCHMARKS.md`.

use std::path::PathBuf;
use std::process::ExitCode;

use stickshift_bench::compare::{compare, report};
use stickshift_bench::env::{thermal_state, Environment};
use stickshift_bench::harness::run_round;
use stickshift_bench::results::{Metric, Round, RunConfig, RunFile, ScenarioResult, SCHEMA};
use stickshift_bench::scenario::{self, Spec};
use stickshift_bench::stats::{summarize, Thresholds};
use stickshift_perf::trace;
use stickshift_render::MetalRenderer;

const USAGE: &str = "\
stickshift-bench: run the engine's performance scenarios and compare runs

USAGE:
    stickshift-bench list
    stickshift-bench run [--out FILE] [--rounds N] [--frames N] [--warmup N]
                         [--only NAME,NAME...] [--spin-us N] [--trace FILE]
    stickshift-bench compare --base FILE... --head FILE... [--threshold PERCENT]
    stickshift-bench summary FILE...

run      Runs every scenario (or --only these) through the engine loop, offscreen,
         and writes every measured frame to FILE (default:
         target/bench/<commit>-<time>.json). Rounds are interleaved: round 1 of
         every scenario, then round 2, and so on. Defaults: 5 rounds of 60 warm-up
         and 300 measured frames. --spin-us plants a busy-wait in every update,
         to check that compare finds a slowdown. --trace also writes every span
         on every thread to FILE, for ui.perfetto.dev; it adds a little time to
         each span, so compare warns about a traced run. Build with --release.
compare  Pools each side's files by scenario and prints a Markdown report to
         stdout: medians, 95% intervals and a verdict per metric. A change under
         --threshold percent (default 2) counts as none.
summary  Pools the files by scenario and prints a Markdown table of medians: the
         results table in docs/BENCHMARKS.md.
list     Names every scenario and what it exercises.

To compare a branch against main, use scripts/bench-ab.sh.
";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("list") => {
            for spec in scenario::all() {
                println!("{:<26} v{}  {}", spec.name, spec.version, spec.about);
            }
            Ok(())
        }
        Some("run") => run(&args[1..]),
        Some("compare") => compare_cmd(&args[1..]),
        Some("summary") => summary_cmd(&args[1..]),
        Some("-h" | "--help" | "help") => {
            print!("{USAGE}");
            Ok(())
        }
        _ => Err(format!("expected a command\n\n{USAGE}")),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("stickshift-bench: {e}");
            ExitCode::FAILURE
        }
    }
}

/// The value after flag `args[*i]`, advancing past it.
fn value<'a>(args: &'a [String], i: &mut usize) -> Result<&'a str, String> {
    *i += 1;
    args.get(*i)
        .map(String::as_str)
        .ok_or_else(|| format!("{} needs a value", args[*i - 1]))
}

fn number(args: &[String], i: &mut usize) -> Result<u32, String> {
    let flag = args[*i].clone();
    let v = value(args, i)?;
    v.parse()
        .map_err(|_| format!("{flag}: `{v}` is not a whole number"))
}

fn run(args: &[String]) -> Result<(), String> {
    let mut config = RunConfig {
        warmup: 60,
        frames: 300,
        rounds: 5,
        width: 1920,
        height: 1080,
        spin_us: 0,
        traced: false,
    };
    let mut out = None;
    let mut trace_out = None;
    let mut only: Option<Vec<String>> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--out" => out = Some(PathBuf::from(value(args, &mut i)?)),
            "--rounds" => config.rounds = number(args, &mut i)?.max(1),
            "--frames" => config.frames = number(args, &mut i)?.max(1),
            "--warmup" => config.warmup = number(args, &mut i)?,
            "--spin-us" => config.spin_us = number(args, &mut i)?,
            "--trace" => trace_out = Some(PathBuf::from(value(args, &mut i)?)),
            "--only" => {
                only = Some(value(args, &mut i)?.split(',').map(str::to_owned).collect());
            }
            other => return Err(format!("run: unknown argument `{other}`\n\n{USAGE}")),
        }
        i += 1;
    }

    let mut specs: Vec<Spec> = scenario::all();
    if let Some(only) = &only {
        if let Some(unknown) = only.iter().find(|n| !specs.iter().any(|s| s.name == *n)) {
            return Err(format!(
                "no scenario `{unknown}` (see `stickshift-bench list`)"
            ));
        }
        specs.retain(|s| only.iter().any(|n| n == s.name));
    }

    let mut renderer = MetalRenderer::try_new_offscreen(config.width, config.height)
        .map_err(|e| format!("no Metal renderer: {e}"))?;
    let mut env = Environment::capture(renderer.device_name());
    if env.profile != "release" {
        eprintln!("warning: a debug build: its times mean nothing; run with --release");
    }
    if env.power != "AC Power" {
        eprintln!(
            "warning: on {}: plug in for numbers you can compare",
            env.power
        );
    }
    eprintln!(
        "{} on {}\n{} scenario(s) × {} round(s), {} warm-up + {} measured frames each",
        env.short_commit(),
        env.machine_line(),
        specs.len(),
        config.rounds,
        config.warmup,
        config.frames
    );

    let mut results: Vec<ScenarioResult> = specs
        .iter()
        .map(|s| ScenarioResult {
            name: s.name.to_owned(),
            version: s.version,
            rounds: Vec::new(),
        })
        .collect();
    config.traced = trace_out.is_some();
    if config.traced {
        trace::start();
    }
    for round in 0..config.rounds {
        for (spec, result) in specs.iter().zip(&mut results) {
            let r = run_round(&mut renderer, spec, &config);
            let frame = r
                .metrics
                .get(Metric::Frame.name())
                .and_then(|c| summarize(&[c]));
            eprintln!(
                "  round {}/{}  {:<26} frame median {:.3} ms",
                round + 1,
                config.rounds,
                spec.name,
                frame.map_or(0.0, |s| s.median)
            );
            result.rounds.push(r);
        }
    }
    env.thermal_end = thermal_state();
    if let Some(path) = &trace_out {
        let recorded = trace::stop();
        recorded
            .write_chrome_json(path)
            .map_err(|e| format!("could not write the trace to {}: {e}", path.display()))?;
        eprintln!(
            "wrote a trace of {} spans to {} (open it in ui.perfetto.dev)",
            recorded.span_count(),
            path.display()
        );
    }

    let file = RunFile {
        schema: SCHEMA,
        env,
        config,
        scenarios: results,
    };
    let path = out.unwrap_or_else(|| {
        PathBuf::from("target/bench").join(format!(
            "{}-{}.json",
            file.env.short_commit(),
            file.env.started_at
        ))
    });
    file.write(&path)?;
    print_summary(std::slice::from_ref(&file))?;
    eprintln!("wrote {}", path.display());
    Ok(())
}

/// Prints a Markdown table, one line per scenario: the medians and tails of
/// every round of it in `files`, pooled. Refuses a scenario whose version
/// differs between the files.
fn print_summary(files: &[RunFile]) -> Result<(), String> {
    let mut pooled: Vec<(&str, u32, Vec<&Round>)> = Vec::new();
    for s in files.iter().flat_map(|f| &f.scenarios) {
        match pooled.iter_mut().find(|(name, ..)| *name == s.name) {
            Some((_, version, rounds)) if *version == s.version => rounds.extend(&s.rounds),
            Some((name, version, _)) => {
                return Err(format!(
                    "{name}: the files hold versions {version} and {} of it",
                    s.version
                ))
            }
            None => pooled.push((&s.name, s.version, s.rounds.iter().collect())),
        }
    }

    let floor = Thresholds::default().floor_ms;
    let ms = |x: f64| {
        if x < floor {
            "–".to_owned()
        } else if x >= 1.0 {
            format!("{x:.2}")
        } else {
            format!("{x:.3}")
        }
    };
    let frames = pooled.first().map_or(0, |(_, _, rounds)| {
        rounds
            .iter()
            .filter_map(|r| r.metrics.get(Metric::Frame.name()))
            .map(Vec::len)
            .sum::<usize>()
    });
    println!(
        "Medians in ms of {} file(s), {} frames of the first scenario; – is under 5 µs.\n",
        files.len(),
        thousands(frames as f64)
    );
    println!(
        "| Scenario | Frame (median / p99) | Update | Physics | Begin | Record | Submit | GPU | Draws (scene / shadow) |"
    );
    println!("|---|---:|---:|---:|---:|---:|---:|---:|---:|");
    for (name, _, rounds) in &pooled {
        let summary = |values: fn(&Round) -> &std::collections::BTreeMap<String, Vec<f64>>,
                       key: &str| {
            let columns: Vec<&[f64]> = rounds
                .iter()
                .filter_map(|r| values(r).get(key).map(Vec::as_slice))
                .collect();
            summarize(&columns)
        };
        let metric = |m: Metric| summary(|r| &r.metrics, m.name());
        let med = |m: Metric| metric(m).map_or("–".into(), |x| ms(x.median));
        let draws = |counter: &str| {
            summary(|r| &r.counters, counter).map_or("–".into(), |c| thousands(c.median))
        };
        println!(
            "| `{name}` | {} | {} | {} | {} | {} | {} | {} | {} / {} |",
            metric(Metric::Frame).map_or("–".into(), |f| format!(
                "{} / {}",
                ms(f.median),
                ms(f.p99)
            )),
            med(Metric::Update),
            med(Metric::Physics),
            med(Metric::Begin),
            med(Metric::Record),
            med(Metric::Submit),
            med(Metric::Gpu),
            draws("scene_draws"),
            draws("shadow_draws"),
        );
    }
    Ok(())
}

/// A whole number with thousands separators: 12,000.
fn thousands(value: f64) -> String {
    let digits = format!("{:.0}", value.round().abs());
    let mut out = String::new();
    if value.round() < 0.0 {
        out.push('-');
    }
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn summary_cmd(args: &[String]) -> Result<(), String> {
    if args.is_empty() {
        return Err(format!("summary needs results files\n\n{USAGE}"));
    }
    let files = args
        .iter()
        .map(|p| RunFile::read(&PathBuf::from(p)))
        .collect::<Result<Vec<_>, _>>()?;
    print_summary(&files)
}

fn compare_cmd(args: &[String]) -> Result<(), String> {
    let mut base = Vec::new();
    let mut head = Vec::new();
    let mut thresholds = Thresholds::default();
    let mut side: Option<&mut Vec<PathBuf>> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--base" => side = Some(&mut base),
            "--head" => side = Some(&mut head),
            "--threshold" => {
                let v = value(args, &mut i)?;
                let pct: f64 = v
                    .parse()
                    .map_err(|_| format!("--threshold: `{v}` is not a number"))?;
                thresholds.change = pct / 100.0;
                side = None;
            }
            path => match side.as_mut() {
                Some(list) => list.push(PathBuf::from(path)),
                None => return Err(format!("compare: `{path}` is not after --base or --head")),
            },
        }
        i += 1;
    }
    if base.is_empty() || head.is_empty() {
        return Err(format!("compare needs --base and --head files\n\n{USAGE}"));
    }
    let read = |paths: &[PathBuf]| -> Result<Vec<RunFile>, String> {
        paths.iter().map(|p| RunFile::read(p)).collect()
    };
    let (base, head) = (read(&base)?, read(&head)?);
    let comparison = compare(&base, &head, thresholds);
    print!("{}", report(&base, &head, &comparison, thresholds));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::thousands;

    #[test]
    fn thousands_are_separated() {
        assert_eq!(thousands(0.0), "0");
        assert_eq!(thousands(999.4), "999");
        assert_eq!(thousands(1000.0), "1,000");
        assert_eq!(thousands(12_000.0), "12,000");
        assert_eq!(thousands(1_234_567.0), "1,234,567");
        assert_eq!(thousands(-4969.0), "-4,969");
    }
}
