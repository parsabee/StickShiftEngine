// Copyright (c) 2026 Parsa Bagheri
//
// This software is released under the Apache-2.0 License.

//! The engine running as WebAssembly.
//!
//! These tests run only on wasm32, under `wasm-bindgen-test-runner` (Node by
//! default): they prove the engine *runs* there, not just that it compiles.
//! Each touches something the browser does differently: the loop and physics
//! stepping, the clock (`std::time::Instant::now` panics on wasm32), the perf
//! timer, and audio with no output device.
//!
//! ```text
//! rustup target add wasm32-unknown-unknown
//! CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUNNER=wasm-bindgen-test-runner \
//!     cargo test -p stickshift-core --no-default-features \
//!     --target wasm32-unknown-unknown --test wasm
//! ```

#![cfg(target_arch = "wasm32")]

use stickshift_core::driver::Loop;
use stickshift_core::headless::Headless;
use stickshift_core::{Audio, Clock, EngineCtx, Game, Session, Volume};
use stickshift_ecs::{PhysicsBodyComponent, TransformComponent};
use stickshift_math::glam::Vec3;
use stickshift_math::Transform;
use stickshift_perf::{Clock as _, SystemClock};
use stickshift_render_api::NullRenderer;
use wasm_bindgen_test::wasm_bindgen_test;

/// A game that drops one box from 10 m and counts its updates.
#[derive(Default)]
struct Drop {
    updates: u32,
}

impl Game for Drop {
    fn init(&mut self, ctx: &mut EngineCtx) {
        let at = Transform::from_position(Vec3::new(0.0, 10.0, 0.0));
        let scene = ctx.scene_mut();
        let body = scene.physics_mut().create_dynamic_body(at);
        scene.physics_mut().add_box_collider(body, Vec3::splat(0.5));
        scene
            .world_mut()
            .spawn((TransformComponent::new(at), PhysicsBodyComponent::new(body)));
    }

    fn update(&mut self, _ctx: &mut EngineCtx, _dt: f32) {
        self.updates += 1;
    }

    fn render(&mut self, _ctx: &mut EngineCtx) {}
}

/// The box's height, read from the physics world.
fn box_height(scene: &stickshift_core::Scene) -> f32 {
    let mut query = scene.world().query::<&PhysicsBodyComponent>();
    let (_entity, body) = query.iter().next().expect("the box");
    scene
        .physics()
        .get_transform(body.handle)
        .expect("a live body")
        .position
        .y
}

#[wasm_bindgen_test]
fn the_loop_runs_a_game_and_steps_its_physics() {
    let mut game = Drop::default();
    let mut h = Headless::new();
    h.run(&mut game, 60);
    assert_eq!(game.updates, 60, "one update per fixed-step frame");
    let y = box_height(h.scene());
    assert!(y < 9.0, "a second of gravity dropped the box (y = {y})");
}

#[wasm_bindgen_test]
fn a_session_reads_the_browsers_clock() {
    // `Clock::Engine` reads `Instant::now`, which panics on wasm32 unless the
    // engine reads the browser's clock instead.
    let mut renderer = NullRenderer::new();
    let mut game = Drop::default();
    let mut session = Session::new(Loop::new(), None, false);
    session.lp.init_once(&mut game, &mut renderer);
    let (first, _) = session.frame(Clock::Engine, &mut game, &mut renderer);
    assert_eq!(first, 1, "the first frame banks exactly one step");
    let (second, _) = session.frame(Clock::Engine, &mut game, &mut renderer);
    assert!(
        second <= 1,
        "an immediate second frame banks almost nothing"
    );

    // A host that passes the browser's own timestamp (`requestAnimationFrame`'s,
    // in nanoseconds) gets the elapsed time between two of them.
    let mut game = Drop::default();
    let mut session = Session::new(Loop::new(), None, false);
    session.lp.init_once(&mut game, &mut renderer);
    let start = 1_000_000_000;
    let _ = session.frame(Clock::Timestamp(start), &mut game, &mut renderer);
    let (steps, _) = session.frame(
        Clock::Timestamp(start + 50_000_000),
        &mut game,
        &mut renderer,
    );
    assert_eq!(steps, 3, "50 ms is three 60 Hz steps");
}

#[wasm_bindgen_test]
fn the_perf_clock_reads_the_browsers_clock() {
    let clock = SystemClock::new();
    let a = clock.now();
    let b = clock.now();
    assert!(b >= a, "the clock never runs backwards");
}

#[wasm_bindgen_test]
fn audio_without_an_output_device_is_silent() {
    // There is no output device here, so opening one falls back to silence;
    // sounds still load (from bytes: there is no filesystem) and play as no-ops.
    let mut audio = Audio::with_output_device();
    assert!(audio.is_silent());
    let sound = audio.load_bytes("beep.wav", vec![0u8; 8]);
    audio.play_once(sound, Volume::UNCHANGED);
    assert_eq!(audio.load_bytes("beep.wav", Vec::new()), sound);
}
