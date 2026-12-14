// Copyright (c) 2026 Parsa Bagheri
//
// This software is released under the Apache-2.0 License.

//! What recording a movie costs the thread that runs the game.
//!
//! A 1920 × 1080 offscreen frame of moving HUD bars, run through a
//! [`Session`] at 60 frames a second (each frame waits for the next display
//! period, as on screen), with and without a 720p recording of every frame. It
//! prints each frame's time on the game's thread: the median, the 99th
//! percentile and the worst, and what the recording added. Runs alternate
//! off, on, on, off so drift falls on both alike.
//!
//! ```sh
//! cargo run --release -p stickshift-bench --example recording_cost
//! cargo run --release -p stickshift-bench --example recording_cost -- 1200 trace.json
//! ```
//!
//! The first argument is the frames per run (600 by default). With a second,
//! the last recorded run is traced to that file (open it in Perfetto).

use std::path::Path;
use std::time::{Duration, Instant};

use stickshift_core::driver::Loop;
use stickshift_core::{Clock, EngineCtx, Game, Recording, Session, VideoSummary, View};
use stickshift_perf::trace;
use stickshift_render::MetalRenderer;
use stickshift_render_api::OverlayQuad;

const WIDTH: u32 = 1920;
const HEIGHT: u32 = 1080;
const PERIOD: Duration = Duration::from_micros(16_667);
const WARM_UP: usize = 60;

/// Bars sliding across the frame, so every frame the encoder sees is new.
struct Bars {
    frame: u32,
}

impl Game for Bars {
    fn init(&mut self, _: &mut EngineCtx) {}
    fn update(&mut self, _: &mut EngineCtx, _: f32) {}
    fn render(&mut self, ctx: &mut EngineCtx) {
        self.frame += 1;
        let renderer = ctx.renderer();
        renderer.begin_frame();
        for i in 0..16u32 {
            let x = ((self.frame * 7 + i * 120) % WIDTH) as f32;
            let shade = i as f32 / 16.0;
            renderer.draw_overlay_quad(&OverlayQuad::solid(
                [x, 0.0, 60.0, HEIGHT as f32],
                [shade, 0.5, 1.0 - shade, 1.0],
            ));
        }
        renderer.submit();
    }
}

/// One run of `frames` frames (after a warm-up), recording to `movie` if
/// given: each frame's milliseconds on this thread, and the movie.
fn run(frames: usize, movie: Option<&Path>, traced: bool) -> (Vec<f64>, Option<VideoSummary>) {
    let mut renderer = MetalRenderer::new_offscreen(WIDTH, HEIGHT).expect("a Metal device");
    let mut game = Bars { frame: 0 };
    let mut session = Session::new(Loop::new(), None, false);
    let _ = session.resume(View::new(WIDTH, HEIGHT, 1.0), &mut game, &mut renderer);
    if let Some(path) = movie {
        session.record(Recording::new(path, 720));
    }
    if traced {
        trace::start();
    }
    let mut times = Vec::with_capacity(frames);
    let mut next = Instant::now();
    for n in 0..WARM_UP + frames {
        next += PERIOD;
        let start = Instant::now();
        let _ = session.frame(Clock::Elapsed(PERIOD), &mut game, &mut renderer);
        if n >= WARM_UP {
            times.push(start.elapsed().as_secs_f64() * 1e3);
        }
        if let Some(wait) = next.checked_duration_since(Instant::now()) {
            std::thread::sleep(wait);
        }
    }
    let summary = session
        .finish_recording(&mut renderer)
        .map(|result| result.expect("a movie"));
    (times, summary)
}

/// The `q` quantile of sorted `values`.
fn quantile(sorted: &[f64], q: f64) -> f64 {
    sorted[((sorted.len() - 1) as f64 * q).round() as usize]
}

fn main() {
    let mut args = std::env::args().skip(1);
    let frames: usize = args
        .next()
        .map_or(600, |a| a.parse().expect("a frame count"));
    let trace_to = args.next();
    let dir =
        std::env::temp_dir().join(format!("stickshift-recording-cost-{}", std::process::id()));
    let movie = dir.join("movie.mp4");

    let (mut off, mut on) = (Vec::new(), Vec::new());
    let mut movies = Vec::new();
    for (i, recording) in [false, true, true, false].into_iter().enumerate() {
        let traced = recording && i == 2 && trace_to.is_some();
        let (times, summary) = run(frames, recording.then_some(movie.as_path()), traced);
        if recording {
            on.extend(times)
        } else {
            off.extend(times)
        }
        movies.extend(summary);
        if traced {
            let path = trace_to.as_deref().expect("a trace path");
            trace::stop()
                .write_chrome_json(Path::new(path))
                .expect("the trace");
            println!("traced the recorded run to {path}");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);

    off.sort_by(f64::total_cmp);
    on.sort_by(f64::total_cmp);
    println!("{frames} frames a run, two runs each, 1920x1080 recorded at 1280x720, 60 fps\n");
    println!("| recording | median ms | p99 ms | worst ms |");
    println!("|---|---:|---:|---:|");
    for (name, times) in [("off", &off), ("on", &on)] {
        println!(
            "| {name} | {:.3} | {:.3} | {:.3} |",
            quantile(times, 0.5),
            quantile(times, 0.99),
            times[times.len() - 1]
        );
    }
    println!(
        "\nrecording adds {:.3} ms at the median and {:.3} ms at p99",
        quantile(&on, 0.5) - quantile(&off, 0.5),
        quantile(&on, 0.99) - quantile(&off, 0.99)
    );
    for movie in movies {
        println!(
            "movie: {} frames written, {} dropped, {:.2} s",
            movie.frames, movie.dropped, movie.seconds
        );
    }
}
