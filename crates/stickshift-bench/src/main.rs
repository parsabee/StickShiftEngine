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
use stickshift_bench::results::{Metric, RunConfig, RunFile, ScenarioResult, SCHEMA};
use stickshift_bench::scenario::{self, Spec};
use stickshift_bench::stats::{summarize, Thresholds};
use stickshift_render::MetalRenderer;

const USAGE: &str = "\
stickshift-bench: run the engine's performance scenarios and compare runs

USAGE:
    stickshift-bench list
    stickshift-bench run [--out FILE] [--rounds N] [--frames N] [--warmup N]
                         [--only NAME,NAME...] [--spin-us N]
    stickshift-bench compare --base FILE... --head FILE... [--threshold PERCENT]

run      Runs every scenario (or --only these) through the engine loop, offscreen,
         and writes every measured frame to FILE (default:
         target/bench/<commit>-<time>.json). Rounds are interleaved: round 1 of
         every scenario, then round 2, and so on. Defaults: 5 rounds of 60 warm-up
         and 300 measured frames. --spin-us plants a busy-wait in every update,
         to check that compare finds a slowdown. Build with --release.
compare  Pools each side's files by scenario and prints a Markdown report to
         stdout: medians, 95% intervals and a verdict per metric. A change under
         --threshold percent (default 2) counts as none.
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
    };
    let mut out = None;
    let mut only: Option<Vec<String>> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--out" => out = Some(PathBuf::from(value(args, &mut i)?)),
            "--rounds" => config.rounds = number(args, &mut i)?.max(1),
            "--frames" => config.frames = number(args, &mut i)?.max(1),
            "--warmup" => config.warmup = number(args, &mut i)?,
            "--spin-us" => config.spin_us = number(args, &mut i)?,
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
    print_summary(&file);
    eprintln!("wrote {}", path.display());
    Ok(())
}

/// One line per scenario: the medians and tails of the run.
fn print_summary(file: &RunFile) {
    println!(
        "| Scenario | Frame ms (median / p99) | Update | Physics | Begin | Record | Submit | GPU ms (median) | Draws (scene / shadow) |"
    );
    println!("|---|---:|---:|---:|---:|---:|---:|---:|---:|");
    for s in &file.scenarios {
        let metric = |m: Metric| {
            let columns: Vec<&[f64]> = s
                .rounds
                .iter()
                .filter_map(|r| r.metrics.get(m.name()).map(Vec::as_slice))
                .collect();
            summarize(&columns)
        };
        let counter = |name: &str| {
            let columns: Vec<&[f64]> = s
                .rounds
                .iter()
                .filter_map(|r| r.counters.get(name).map(Vec::as_slice))
                .collect();
            summarize(&columns).map_or(0.0, |c| c.median)
        };
        let med = |m: Metric| metric(m).map_or("–".into(), |x| format!("{:.3}", x.median));
        let frame = metric(Metric::Frame);
        println!(
            "| {} | {} | {} | {} | {} | {} | {} | {} | {:.0} ({:.0} / {:.0}) |",
            s.name,
            frame.map_or("–".into(), |f| format!("{:.3} / {:.3}", f.median, f.p99)),
            med(Metric::Update),
            med(Metric::Physics),
            med(Metric::Begin),
            med(Metric::Record),
            med(Metric::Submit),
            med(Metric::Gpu),
            counter("draws"),
            counter("scene_draws"),
            counter("shadow_draws"),
        );
    }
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
