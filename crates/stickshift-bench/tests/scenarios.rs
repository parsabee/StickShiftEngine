// Copyright (c) 2026 Parsa Bagheri
//
// This software is released under the Apache-2.0 License.

//! Every scenario, run for a few frames through the engine loop on a real Metal
//! device. Skipped without one, unless `STICKSHIFT_REQUIRE_GPU=1` (CI sets it).

use std::io::Write as _;

use stickshift_bench::harness::run_round;
use stickshift_bench::results::{Metric, Round, RunConfig};
use stickshift_bench::scenario;
use stickshift_render::MetalRenderer;

fn renderer() -> Option<MetalRenderer> {
    match MetalRenderer::try_new_offscreen(320, 180) {
        Ok(r) => Some(r),
        Err(e) => {
            let require = std::env::var("STICKSHIFT_REQUIRE_GPU")
                .is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
            assert!(
                !require,
                "no Metal device ({e}), and STICKSHIFT_REQUIRE_GPU is set"
            );
            let _ = writeln!(std::io::stderr(), "SKIPPED: no Metal device ({e})");
            None
        }
    }
}

fn config(frames: u32, spin_us: u32) -> RunConfig {
    RunConfig {
        warmup: 2,
        frames,
        rounds: 1,
        width: 320,
        height: 180,
        spin_us,
        traced: false,
    }
}

fn column(round: &Round, metric: Metric) -> &[f64] {
    round.metrics.get(metric.name()).map_or(&[], Vec::as_slice)
}

#[test]
fn every_scenario_runs_and_records_every_frame() {
    let Some(mut renderer) = renderer() else {
        return;
    };
    let frames = 4;
    for spec in scenario::all() {
        let first = run_round(&mut renderer, &spec, &config(frames, 0));
        for metric in Metric::ALL {
            let values = column(&first, metric);
            if metric == Metric::Gpu {
                assert!(
                    !values.is_empty() && values.len() <= frames as usize,
                    "{}: {} GPU times",
                    spec.name,
                    values.len()
                );
            } else {
                assert_eq!(
                    values.len(),
                    frames as usize,
                    "{}: {}",
                    spec.name,
                    metric.name()
                );
            }
            assert!(
                values.iter().all(|v| v.is_finite() && *v >= 0.0),
                "{}: {} {values:?}",
                spec.name,
                metric.name()
            );
        }
        // One fixed update per frame, always: the fixed clock.
        assert!(
            first.counters["steps"].iter().all(|&s| s == 1.0),
            "{}",
            spec.name
        );

        // A second round does exactly the same work: scenarios are deterministic.
        let second = run_round(&mut renderer, &spec, &config(frames, 0));
        for (name, values) in &first.counters {
            assert_eq!(
                &second.counters[name], values,
                "{}: `{name}` differs between rounds",
                spec.name
            );
        }

        // And the scenario cleans up after itself.
        assert_eq!(renderer.live_mesh_count(), 0, "{} left meshes", spec.name);
        assert_eq!(
            renderer.live_pipeline_count(),
            0,
            "{} left pipelines",
            spec.name
        );
    }
}

#[test]
fn a_planted_spin_shows_up_in_update_and_frame() {
    let Some(mut renderer) = renderer() else {
        return;
    };
    let spec = scenario::all()
        .into_iter()
        .find(|s| s.name == "cubes-100")
        .unwrap();
    let round = run_round(&mut renderer, &spec, &config(4, 3000));
    for metric in [Metric::Update, Metric::Frame] {
        assert!(
            column(&round, metric).iter().all(|&ms| ms >= 3.0),
            "{}: {:?}",
            metric.name(),
            column(&round, metric)
        );
    }
}
