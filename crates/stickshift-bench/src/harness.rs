// Copyright (c) 2026 Parsa Bagheri
//
// This software is released under the Apache-2.0 License.

//! The harness: runs a scenario's round through the engine loop and times every
//! frame.
//!
//! A round is what a windowed game does, minus the window: a fresh
//! [`Loop`], the game's `init`, then frames of
//! [`drive_frame`] on a fixed clock (exactly one fixed update per frame, so every
//! round does the same work), each followed by a submit. The frames go to an
//! offscreen Metal target with up to three in flight, as on screen, and nothing
//! waits for vsync.
//!
//! What a frame is split into (see [`Metric`]):
//!
//! ```text
//! |------------------------------- frame ---------------------------------|
//! |-- update --|-- physics --|-- begin --|---- record ----|---- submit ----|
//!   fixed steps   scene step   frame slot  game's render    encode, commit
//! ```
//!
//! The submit is the renderer's non-blocking one: an offscreen target's
//! `FrameRecorder::submit` would wait for the GPU, which a frame on screen never
//! does. GPU times are read back as frames complete.

use std::time::{Duration, Instant};

use stickshift_core::driver::{drive_frame, Loop};
use stickshift_core::{EngineCtx, Game, FIXED_DT_DURATION};
use stickshift_perf::trace;
use stickshift_render::MetalRenderer;
use stickshift_render_api::RenderDevice;

use crate::env::thermal_state;
use crate::results::{Metric, Round, RunConfig};
use crate::scenario::{Spec, Workload};

/// A scenario's game wrapped to time it: its updates (and the planted spin),
/// and the frame-opening part of its render.
struct Timed {
    inner: Box<dyn Workload>,
    spin: Duration,
    update: Duration,
    begin: Duration,
}

impl Game for Timed {
    fn init(&mut self, ctx: &mut EngineCtx) {
        self.inner.init(ctx);
    }

    fn update(&mut self, ctx: &mut EngineCtx, dt: f32) {
        let start = Instant::now();
        self.inner.update(ctx, dt);
        spin(self.spin);
        self.update += start.elapsed();
    }

    fn render(&mut self, ctx: &mut EngineCtx) {
        // The harness opens the frame for every scenario, as a game would at the
        // top of its render, and the harness submits it after the loop returns.
        let start = Instant::now();
        {
            let _begin = trace::span("begin");
            ctx.renderer().begin_frame();
        }
        self.begin += start.elapsed();
        self.inner.render(ctx);
    }
}

/// Busy-wait for `time`: a planted slowdown that, unlike a sleep, holds the CPU
/// exactly as long as asked.
fn spin(time: Duration) {
    if time.is_zero() {
        return;
    }
    let start = Instant::now();
    while start.elapsed() < time {
        std::hint::spin_loop();
    }
}

/// Append one frame's `value` to `metric`'s column.
fn column(round: &mut Round, metric: Metric, value: f64) {
    round
        .metrics
        .entry(metric.name().to_owned())
        .or_default()
        .push(value);
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

/// Wait until the GPU has finished every frame submitted to it.
fn wait_idle(renderer: &MetalRenderer) {
    while renderer.completed_frame_count() < renderer.submitted_frame_count() {
        std::thread::sleep(Duration::from_micros(100));
    }
}

/// Run one round of `spec`.
pub fn run_round(renderer: &mut MetalRenderer, spec: &Spec, config: &RunConfig) -> Round {
    // In a trace, the round is a span named for its scenario.
    let _round = trace::span(spec.name);
    wait_idle(renderer);
    let thermal_start = thermal_state();

    let mut lp = Loop::new();
    lp.camera
        .set_aspect_ratio(config.width as f32 / config.height as f32);
    // Queued before init, so init already sees it and the loop applies it to
    // the renderer before the first frame.
    lp.graphics.request(spec.graphics);
    let mut game = Timed {
        inner: (spec.build)(),
        spin: Duration::from_micros(u64::from(config.spin_us)),
        update: Duration::ZERO,
        begin: Duration::ZERO,
    };
    lp.init_once(&mut game, renderer);

    let mut round = Round::default();
    let mut first_measured = None;
    let mut collected = renderer.completed_frame_count();
    let mut gpu = Vec::with_capacity(config.frames as usize);
    let mut counters = Vec::new();

    for frame in 0..config.warmup + config.frames {
        let measured = frame >= config.warmup;
        game.update = Duration::ZERO;
        game.begin = Duration::ZERO;

        let start = Instant::now();
        let steps = drive_frame(&mut lp, &mut game, renderer, FIXED_DT_DURATION);
        let looped = Instant::now();
        let number = {
            let _submit = trace::span("submit");
            renderer.submit_async()
        };
        let end = Instant::now();

        if measured {
            if first_measured.is_none() {
                first_measured = number;
            }
            let sample = lp.perf.last_frame().unwrap_or_default();
            column(&mut round, Metric::Frame, ms(end - start));
            column(&mut round, Metric::Update, ms(game.update));
            column(&mut round, Metric::Physics, ms(sample.physics_time));
            column(&mut round, Metric::Begin, ms(game.begin));
            column(
                &mut round,
                Metric::Record,
                ms(sample.render_time.saturating_sub(game.begin)),
            );
            column(&mut round, Metric::Submit, ms(end - looped));

            counters.clear();
            counters.push(("steps", f64::from(steps)));
            if let Some(stats) = renderer.frame_stats() {
                counters.push(("draws", f64::from(stats.draws)));
                counters.push(("lights", f64::from(stats.lights)));
                counters.push(("dropped_lights", f64::from(stats.dropped_lights)));
            }
            counters.push(("scene_draws", f64::from(renderer.scene_draw_count())));
            counters.push(("shadow_draws", f64::from(renderer.shadow_draw_count())));
            game.inner.counters(&lp.scene, &mut counters);
            for &(name, value) in &counters {
                round
                    .counters
                    .entry(name.to_owned())
                    .or_default()
                    .push(value);
            }
        }
        collect_gpu(renderer, &mut collected, first_measured, &mut gpu);
    }
    wait_idle(renderer);
    collect_gpu(renderer, &mut collected, first_measured, &mut gpu);
    round.metrics.insert(Metric::Gpu.name().to_owned(), gpu);

    game.inner.teardown(renderer);
    wait_idle(renderer);
    round.thermal = [thermal_start, thermal_state()];
    round
}

/// Append the GPU times of measured frames completed since `collected`. The
/// renderer keeps only the last 64, so this runs every frame.
fn collect_gpu(
    renderer: &MetalRenderer,
    collected: &mut u64,
    first_measured: Option<u64>,
    gpu: &mut Vec<f64>,
) {
    let completed = renderer.completed_frame_count();
    if let Some(first) = first_measured {
        for frame in (*collected + 1).max(first)..=completed {
            if let Some(time) = renderer.gpu_frame_time(frame) {
                gpu.push(ms(time));
            }
        }
    }
    *collected = completed;
}
