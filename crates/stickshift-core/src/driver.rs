// Copyright (c) 2026 Parsa Bagheri
//
// This software is released under the Apache-2.0 License.

//! The shared engine loop both drivers run.
//!
//! The [`headless`](crate::headless) driver and the winit [windowed](crate::run)
//! entry differ only in where they get their input, their render backend, and
//! their clock. The *cadence* — init-once, then fixed-timestep `update`s draining
//! the [`Accumulator`] followed by one `render` — is
//! identical, so it lives here as [`drive_frame`], operating on the shared
//! engine state in [`Loop`]. This is the single loop implementation the design
//! calls for: neither driver reimplements the accumulator.

use std::time::Duration;
use stickshift_audio::Audio;
use stickshift_camera::Camera;
use stickshift_perf::{trace, PerfTracker};
use stickshift_scene::{Scene, StreamingConfig};

use crate::context::{EngineCtx, Renderer};
use crate::game::Game;
use crate::graphics::{GraphicsSettings, GraphicsState};
use crate::input::InputState;
use crate::timestep::{Accumulator, FIXED_DT};

/// The engine state both drivers own and hand to [`drive_frame`].
///
/// Holds everything platform-neutral: the [`Scene`] (which owns the ECS world and
/// the physics world), the [`InputState`] snapshot, the [`PerfTracker`], the
/// fixed-timestep [`Accumulator`], and the once-only `init` latch. The render
/// backend is deliberately *not* in here — each driver owns its renderer
/// differently (a `NullRenderer` by value in headless, a `Box<dyn Renderer>` in
/// the windowed app) and passes it into [`drive_frame`] by `&mut dyn Renderer`.
pub struct Loop {
    /// The simulation scene (ECS world + physics world + streaming/rebase state)
    /// the game mutates. Replaces the bare `World` the loop used to own.
    pub scene: Scene,
    /// The current input snapshot the game reads.
    pub input: InputState,
    /// The audio layer the game reaches through
    /// [`EngineCtx::audio`](crate::EngineCtx::audio).
    ///
    /// [`Loop::new`] leaves this **silent**: a fresh loop opens no audio device, so
    /// headless runs, unit tests and the `--smoke` oracle are quiet and need no
    /// hardware. The windowed entry replaces it with
    /// [`Audio::with_output_device`] once, at startup — which itself falls back to
    /// silence if the machine has no output. Either way the game's calls are
    /// identical.
    pub audio: Audio,
    /// The engine-owned [`Camera`]. The game drives it through
    /// [`EngineCtx::camera_mut`](crate::EngineCtx::camera_mut) (e.g. via a chase
    /// controller); each frame the driver pushes its view-projection across the
    /// render seam before [`Game::render`], so the game owns
    /// the view while the render backend stays camera-free.
    pub camera: Camera,
    /// Frame-timing tracker.
    pub perf: PerfTracker,
    /// The fixed-timestep accumulator shared with the windowed driver.
    pub accumulator: Accumulator,
    /// Whether [`Game::init`] has already run.
    pub initialized: bool,
    /// The graphics settings in effect, plus any queued change. Games
    /// reach it through [`EngineCtx::graphics_settings`](crate::EngineCtx::graphics_settings)
    /// / [`set_graphics_settings`](crate::EngineCtx::set_graphics_settings); a
    /// platform layer (the built-in menu) queues changes with
    /// [`GraphicsState::request`] and watches [`GraphicsState::revision`].
    pub graphics: GraphicsState,
    /// Set when the game calls
    /// [`EngineCtx::request_exit`](crate::EngineCtx::request_exit). The windowed
    /// driver closes the window after the frame; the headless harness stops its
    /// [`run`](crate::headless::Headless::run) early.
    pub exit_requested: bool,
}

impl Loop {
    /// A fresh loop: empty scene, no input, **silent audio**, zeroed accumulator,
    /// un-initialized, and a default [`Camera`] at `DEFAULT_ASPECT`.
    ///
    /// Audio starts silent rather than device-bound so that constructing a loop —
    /// which every test and the headless driver do — never opens hardware; see
    /// [`audio`](Self::audio).
    #[must_use]
    pub fn new() -> Self {
        Self {
            scene: Scene::new(),
            input: InputState::new(),
            audio: Audio::silent(),
            camera: Camera::new(Self::DEFAULT_ASPECT),
            perf: PerfTracker::new(),
            accumulator: Accumulator::new(),
            initialized: false,
            graphics: GraphicsState::default(),
            exit_requested: false,
        }
    }

    /// Default camera aspect ratio (4:3) until a driver reports a real viewport
    /// size. The windowed driver updates it on resize; the headless driver never
    /// renders pixels, so the value is inconsequential there.
    const DEFAULT_ASPECT: f32 = 4.0 / 3.0;

    /// Run [`Game::init`] once, against `renderer`.
    ///
    /// Idempotent: the first call inits and latches; later calls are no-ops. Both
    /// drivers call this before their first frame (the windowed driver on first
    /// `resumed`, headless on the first `run`).
    ///
    /// Graphics settings: a change queued before init (e.g. settings a
    /// windowed run restored from the last launch) takes effect *before*
    /// [`Game::init`], so the game reads the real value there. Right after init
    /// the loop records the scene's streaming reach as the 100% draw distance and
    /// applies the settings to the scene and the renderer. That initial apply
    /// does not call [`Game::graphics_settings_changed`] or bump the revision.
    pub fn init_once<G: Game>(&mut self, game: &mut G, renderer: &mut dyn Renderer) {
        if !self.initialized {
            if let Some(settings) = self.graphics.take_pending() {
                self.graphics.set_current(settings);
            }
            let snapshot = self.perf.snapshot();
            let mut ctx = EngineCtx::new(
                &mut self.scene,
                renderer,
                &mut self.camera,
                &self.input,
                &mut self.audio,
                &mut self.graphics,
                &mut self.exit_requested,
                snapshot,
                0.0,
            );
            game.init(&mut ctx);
            self.initialized = true;
            self.graphics
                .set_base_spawn_ahead(self.scene.config().spawn_ahead);
            self.push_graphics(renderer);
        }
    }

    /// Apply a queued graphics-settings change, if there is one and it differs
    /// from the current value.
    ///
    /// Pushes the renderer half across the seam, rescales the scene's streaming
    /// reach, bumps [`GraphicsState::revision`], and calls
    /// [`Game::graphics_settings_changed`]. Returns the newly applied settings, or
    /// `None` if nothing changed. [`drive_frame`] calls this at the start of every
    /// frame; a driver may also call it between frames. Before
    /// [`init_once`](Self::init_once) it does nothing, and the request stays queued
    /// for init.
    pub fn apply_pending_graphics<G: Game>(
        &mut self,
        game: &mut G,
        renderer: &mut dyn Renderer,
    ) -> Option<GraphicsSettings> {
        if !self.initialized {
            return None;
        }
        let settings = self.graphics.take_pending()?;
        if settings == self.graphics.current() {
            return None;
        }
        self.graphics.set_current(settings);
        self.graphics.bump_revision();
        self.push_graphics(renderer);

        let snapshot = self.perf.snapshot();
        let mut ctx = EngineCtx::new(
            &mut self.scene,
            renderer,
            &mut self.camera,
            &self.input,
            &mut self.audio,
            &mut self.graphics,
            &mut self.exit_requested,
            snapshot,
            0.0,
        );
        game.graphics_settings_changed(&mut ctx, &settings);
        Some(settings)
    }

    /// Push the current graphics settings to the renderer and the scene.
    fn push_graphics(&mut self, renderer: &mut dyn Renderer) {
        let settings = self.graphics.current();
        renderer.set_render_settings(&settings.render_settings());
        if let Some(base) = self.graphics.base_spawn_ahead() {
            // Only the reach changes; axis and spacing are untouched, which is
            // what `Scene::set_config` allows mid-stream.
            let config = StreamingConfig {
                spawn_ahead: base * settings.draw_distance.scale(),
                ..self.scene.config()
            };
            self.scene.set_config(config);
        }
    }
}

impl Default for Loop {
    fn default() -> Self {
        Self::new()
    }
}

/// Advance one display frame: bank `elapsed`, run the fixed `update` steps, then
/// `render` once. Returns the number of `update` steps run this frame.
///
/// This is the whole shared cadence. `elapsed` is the real time since the
/// previous frame — a synthetic delta in headless, a measured monotonic delta in
/// the windowed driver. The accumulator turns it into a whole number of
/// [`FIXED_DT`] steps (clamped against the spiral of death); each step calls
/// [`Game::update`]`(ctx, FIXED_DT)` and then advances the
/// [`Scene`]'s physics by one fixed step ([`Scene::step_physics`]), so physics is
/// integrated exactly once per fixed update in lockstep with the simulation.
/// After the update steps, a single [`Game::render`] runs with
/// the leftover interpolation [`alpha`](crate::EngineCtx::alpha).
///
/// Ordering within a fixed step is `update` → `step_physics`: the game applies
/// intents (forces, spawns, streaming) first, then the solver integrates and syncs
/// dynamic transforms back into the ECS. A game that also rebases should call
/// [`Scene::maybe_rebase`] from its `update` *after* driving streaming — the
/// documented `stream` → `step_physics` → `maybe_rebase` order lives in
/// `stickshift-scene`; since the loop steps physics right after `update`, a game rebases
/// at the top of the *next* `update` (i.e. between this step and the next).
///
/// [`init_once`](Loop::init_once) must have run first.
pub fn drive_frame<G: Game>(
    lp: &mut Loop,
    game: &mut G,
    renderer: &mut dyn Renderer,
    elapsed: Duration,
) -> u32 {
    // Trace spans (`stickshift_perf::trace`): nothing unless a trace is on.
    let _frame = trace::span("frame");
    // A graphics-settings change queued last frame (by the game or a settings
    // UI) lands here, between frames, before any simulation.
    lp.apply_pending_graphics(game, renderer);

    lp.perf.begin_frame();
    let snapshot = lp.perf.snapshot();

    let steps = lp.accumulator.advance(elapsed);

    // Fixed-timestep updates: 0..N, each with the constant FIXED_DT, each
    // followed by exactly one physics step so the solver stays in lockstep.
    for _ in 0..steps {
        {
            let _update = trace::span("update");
            let mut ctx = EngineCtx::new(
                &mut lp.scene,
                renderer,
                &mut lp.camera,
                &lp.input,
                &mut lp.audio,
                &mut lp.graphics,
                &mut lp.exit_requested,
                snapshot,
                0.0,
            );
            game.update(&mut ctx, FIXED_DT);
        }
        // Snapshot input edges for the next step so a held key fires
        // `is_key_just_pressed` exactly once.
        lp.input.advance_frame();
        lp.perf.mark_start();
        {
            let _physics = trace::span("physics");
            lp.scene.step_physics();
        }
        lp.perf.mark_physics();
    }

    // Push the engine camera's view-projection across the render seam BEFORE the
    // game records its frame. The seam value is sticky, so the game's
    // own `begin_frame` inside `render` preserves it and every draw this frame is
    // drawn from the camera the game last positioned (e.g. a chase controller in
    // `update`). A game that moves the camera in `render` instead gets it pushed
    // again by `EngineCtx::renderer`, before the draws it then records. The
    // backend below the seam owns no camera — only this matrix.
    renderer.set_view_projection(lp.camera.view_projection_matrix());
    // The camera's world position goes with it: view-dependent shading
    // (specular) needs to know where the eye is, and the matrix alone does not say
    // — recovering it by inverting the view-projection would be both wasteful and
    // numerically fragile. Pushed here, next to the matrix it must agree with, so
    // the two can never describe different cameras.
    renderer.set_camera_position(lp.camera.position());
    // Particles move on simulated time: the fixed steps this frame ran, so they
    // keep pace with the game (and stand still on a frame that ran none). Once
    // per frame, after the updates that fired this frame's bursts and before the
    // frame that draws them.
    renderer.advance_particles(steps as f32 * FIXED_DT);

    // Exactly one render per frame, carrying the interpolation alpha.
    lp.perf.mark_start();
    {
        let _render = trace::span("render");
        let alpha = lp.accumulator.alpha();
        let mut ctx = EngineCtx::new(
            &mut lp.scene,
            renderer,
            &mut lp.camera,
            &lp.input,
            &mut lp.audio,
            &mut lp.graphics,
            &mut lp.exit_requested,
            snapshot,
            alpha,
        );
        game.render(&mut ctx);
    }
    lp.perf.mark_render();
    // The newest frame the GPU has finished (a few frames back), if the
    // renderer measures it; the tracker counts each frame once.
    if let Some(gpu) = renderer.last_gpu_frame_time() {
        lp.perf.record_gpu_time(gpu.frame, gpu.duration);
    }

    lp.perf.end_frame();
    steps
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::timestep::MAX_STEPS_PER_FRAME;
    use stickshift_render_api::NullRenderer;

    /// A game that counts how many times each hook fired, so the loop's cadence
    /// can be asserted directly.
    #[derive(Default)]
    struct Counter {
        updates: u32,
        renders: u32,
        /// The interpolation alpha seen on the most recent `render`.
        last_alpha: f32,
    }

    impl Game for Counter {
        fn init(&mut self, _ctx: &mut EngineCtx) {}
        fn update(&mut self, _ctx: &mut EngineCtx, _dt: f32) {
            self.updates += 1;
        }
        fn render(&mut self, ctx: &mut EngineCtx) {
            self.renders += 1;
            self.last_alpha = ctx.alpha();
        }
    }

    /// Drive `frames` frames feeding `per_frame` of **synthetic** elapsed time
    /// each frame (no wall clock), returning the game's hook counts.
    fn drive_synthetic(per_frame: Duration, frames: u32) -> Counter {
        let mut lp = Loop::new();
        let mut renderer = NullRenderer::new();
        let mut game = Counter::default();
        lp.init_once(&mut game, &mut renderer);
        for _ in 0..frames {
            drive_frame(&mut lp, &mut game, &mut renderer, per_frame);
        }
        game
    }

    /// A trace shows each frame, its fixed steps and its render, on the thread
    /// that ran them: here two frames of two steps each.
    #[test]
    fn a_trace_shows_the_frame_and_its_parts() {
        trace::start();
        drive_synthetic(Duration::from_secs_f64(2.0 / 60.0), 2);
        let recorded = trace::stop();
        let here = std::thread::current();
        let names: Vec<&str> = recorded
            .threads()
            .iter()
            .find(|t| Some(t.name.as_str()) == here.name())
            .expect("this thread's spans")
            .spans
            .iter()
            .map(|s| s.name)
            .collect();
        let frame = ["frame", "update", "physics", "update", "physics", "render"];
        assert_eq!(names, [frame, frame].concat());
    }

    /// **Framerate independence through the shared loop:** feeding one simulated
    /// second at 60 Hz (60 frames × 1/60 s) and at 120 Hz (120 frames × 1/120 s)
    /// runs the *same* number of fixed `update`s, while `render` runs exactly once
    /// per frame at each rate. Uses a synthetic per-frame delta, never wall time.
    #[test]
    fn same_update_count_at_60hz_and_120hz_through_the_loop() {
        let at_60 = drive_synthetic(Duration::from_secs_f64(1.0 / 60.0), 60);
        let at_120 = drive_synthetic(Duration::from_secs_f64(1.0 / 120.0), 120);

        // Same simulated-update count regardless of display rate (± remainder,
        // which is exactly zero here for one clean second).
        assert_eq!(at_60.updates, at_120.updates);
        assert_eq!(at_60.updates, 60);

        // One render per frame at each rate.
        assert_eq!(at_60.renders, 60);
        assert_eq!(at_120.renders, 120);
    }

    /// The render path sees the interpolation alpha. At 120 Hz half the frames
    /// land mid-step, so a non-zero alpha must appear.
    #[test]
    fn render_receives_interpolation_alpha() {
        // Feed a steady half-step per frame: alpha goes 0.5, 0.0, 0.5, ... so the
        // third frame renders half a step past its last update.
        let g = drive_synthetic(Duration::from_secs_f64(1.0 / 120.0), 3);
        assert!(
            (g.last_alpha - 0.5).abs() < 1e-2,
            "alpha after 3 half-step frames: {}",
            g.last_alpha
        );
    }

    /// The spiral-of-death clamp, exercised through the whole loop: a single frame
    /// with a huge synthetic delta runs at most `MAX_STEPS_PER_FRAME` `update`s
    /// (still exactly one `render`), and the surplus is dropped so the next frame
    /// does not owe a second burst.
    #[test]
    fn loop_clamps_catch_up_on_a_long_stall() {
        let mut lp = Loop::new();
        let mut renderer = NullRenderer::new();
        let mut game = Counter::default();
        lp.init_once(&mut game, &mut renderer);

        // One giant frame (10 s) — unclamped this would be 600 updates.
        let steps = drive_frame(&mut lp, &mut game, &mut renderer, Duration::from_secs(10));
        assert_eq!(steps, MAX_STEPS_PER_FRAME);
        assert_eq!(game.updates, MAX_STEPS_PER_FRAME);
        assert_eq!(game.renders, 1);

        // Surplus discarded: an immediate zero-time frame runs no update.
        let steps2 = drive_frame(&mut lp, &mut game, &mut renderer, Duration::ZERO);
        assert_eq!(steps2, 0);
        assert_eq!(game.updates, MAX_STEPS_PER_FRAME);
        assert_eq!(game.renders, 2);
    }

    /// Particles advance on simulated time: each frame by exactly the fixed steps
    /// it ran, so a stall clamped to `MAX_STEPS_PER_FRAME` moves them only as far
    /// as the game moved, and a frame that ran no step moves them not at all.
    #[test]
    fn particles_advance_by_the_fixed_steps_each_frame_ran() {
        let mut lp = Loop::new();
        let mut renderer = NullRenderer::new();
        let mut game = Counter::default();
        lp.init_once(&mut game, &mut renderer);
        let step = f64::from(FIXED_DT);

        drive_frame(
            &mut lp,
            &mut game,
            &mut renderer,
            Duration::from_secs_f64(3.0 * step),
        );
        assert!((renderer.particle_time() - 3.0 * step).abs() < 1e-6);
        drive_frame(&mut lp, &mut game, &mut renderer, Duration::ZERO);
        assert!(
            (renderer.particle_time() - 3.0 * step).abs() < 1e-6,
            "no step, no time"
        );
        drive_frame(&mut lp, &mut game, &mut renderer, Duration::from_secs(10));
        let clamped = (3 + MAX_STEPS_PER_FRAME) as f64 * step;
        assert!(
            (renderer.particle_time() - clamped).abs() < 1e-5,
            "only the clamped steps"
        );
    }

    /// The engine owns the camera and pushes its view-projection across the render
    /// seam each frame **before** `Game::render`. A game that moves the
    /// camera in `update` sees that pose reflected in the recorder before it draws.
    #[test]
    fn driver_pushes_the_engine_camera_view_projection_before_render() {
        use stickshift_math::glam::Vec3;

        /// A game that moves the engine camera in `update` and records a one-draw
        /// frame in `render` (whose `begin_frame` must not clear the seam camera).
        #[derive(Default)]
        struct MovesCamera;
        impl Game for MovesCamera {
            fn init(&mut self, _ctx: &mut EngineCtx) {}
            fn update(&mut self, ctx: &mut EngineCtx, _dt: f32) {
                ctx.camera_mut().set_position(Vec3::new(1.0, 2.0, 3.0));
                ctx.camera_mut().set_target(Vec3::ZERO);
            }
            fn render(&mut self, ctx: &mut EngineCtx) {
                ctx.renderer().begin_frame();
                ctx.renderer().submit();
            }
        }

        let mut lp = Loop::new();
        let mut renderer = NullRenderer::new();
        let mut game = MovesCamera;
        lp.init_once(&mut game, &mut renderer);
        drive_frame(
            &mut lp,
            &mut game,
            &mut renderer,
            Duration::from_secs_f64(f64::from(FIXED_DT)),
        );

        // The engine pushed the moved camera's view-projection through the seam,
        // and the game's begin_frame did not clear it (sticky), so the recorder
        // still holds exactly the engine camera's view-projection.
        let expected = lp.camera.view_projection_matrix();
        assert_eq!(renderer.view_projection(), Some(expected));
    }

    /// A game that positions the camera in `render` (as `EngineCtx::camera_mut`
    /// suggests) draws with that camera in the same frame, not the frame after.
    #[test]
    fn a_camera_moved_in_render_is_used_by_that_frames_draws() {
        use stickshift_math::glam::{Mat4, Vec3};
        use stickshift_math::Transform;
        use stickshift_render_api::{
            MaterialParams, MeshData, MeshHandle, PipelineDescriptor, PipelineHandle, PipelineKind,
        };

        /// Moves the camera to `x = frame` each render, then draws one mesh.
        #[derive(Default)]
        struct MovesCameraInRender {
            frame: f32,
            mesh: Option<(MeshHandle, PipelineHandle)>,
            /// The engine camera's view-projection after each render's move.
            expected: Vec<Mat4>,
        }
        impl Game for MovesCameraInRender {
            fn init(&mut self, ctx: &mut EngineCtx) {
                let layout = PipelineKind::VertexColor.vertex_layout();
                let vertices = vec![0u8; 3 * layout.stride as usize];
                let r = ctx.renderer();
                let mesh = r.create_mesh(&MeshData {
                    vertices: &vertices,
                    indices: &[0, 1, 2],
                    layout,
                });
                let pipeline =
                    r.create_pipeline(&PipelineDescriptor::new(PipelineKind::VertexColor));
                self.mesh = Some((mesh, pipeline));
            }
            fn update(&mut self, _ctx: &mut EngineCtx, _dt: f32) {}
            fn render(&mut self, ctx: &mut EngineCtx) {
                self.frame += 1.0;
                let camera = ctx.camera_mut();
                camera.set_position(Vec3::new(self.frame, 2.0, 10.0));
                camera.set_target(Vec3::new(self.frame, 0.0, 0.0));
                self.expected.push(ctx.camera().view_projection_matrix());
                let (mesh, pipeline) = self.mesh.unwrap();
                let r = ctx.renderer();
                r.begin_frame();
                r.set_pipeline(pipeline);
                r.draw_mesh(mesh, &Transform::identity(), &MaterialParams::default());
                r.submit();
            }
        }

        let mut lp = Loop::new();
        let mut renderer = NullRenderer::new();
        let mut game = MovesCameraInRender::default();
        lp.init_once(&mut game, &mut renderer);
        for _ in 0..3 {
            drive_frame(
                &mut lp,
                &mut game,
                &mut renderer,
                Duration::from_secs_f64(f64::from(FIXED_DT)),
            );
        }

        let used: Vec<Option<Mat4>> = renderer.draws().iter().map(|d| d.view_projection).collect();
        let expected: Vec<Option<Mat4>> = game.expected.iter().copied().map(Some).collect();
        assert_eq!(used, expected, "each frame drew from the camera it set");
        assert_eq!(renderer.camera_position(), Some(lp.camera.position()));
    }

    /// The loop times physics (every fixed step) and the game's render into the
    /// perf tracker, alongside the frame's CPU time.
    #[test]
    fn the_loop_records_physics_and_render_time() {
        struct SlowRender;
        impl Game for SlowRender {
            fn init(&mut self, _ctx: &mut EngineCtx) {}
            fn update(&mut self, _ctx: &mut EngineCtx, _dt: f32) {}
            fn render(&mut self, _ctx: &mut EngineCtx) {
                std::thread::sleep(Duration::from_millis(2));
            }
        }

        let mut lp = Loop::new();
        let mut renderer = NullRenderer::new();
        let mut game = SlowRender;
        lp.init_once(&mut game, &mut renderer);
        for _ in 0..3 {
            drive_frame(
                &mut lp,
                &mut game,
                &mut renderer,
                Duration::from_secs_f64(f64::from(FIXED_DT)),
            );
        }
        let snap = lp.perf.snapshot();
        assert!(snap.avg_render_time >= Duration::from_millis(2), "{snap:?}");
        assert!(snap.avg_physics_time > Duration::ZERO, "{snap:?}");
        assert!(snap.avg_cpu_time >= snap.avg_render_time + snap.avg_physics_time);
    }

    /// The loop owns the audio layer and hands it to the game through
    /// [`EngineCtx::audio`] — and a loop built by [`Loop::new`] opens
    /// **no output device**. So a game loads and plays unconditionally (no `cfg`,
    /// no availability check) while a device-less test still asserts exactly what
    /// it asked to hear.
    #[test]
    fn the_loop_hands_the_game_a_silent_audio_layer() {
        use stickshift_audio::{SoundHandle, Volume};

        /// A game that loads one sound in `init` and, every step, asks for it once
        /// as a one-shot and (repeatedly) as the looping bed.
        #[derive(Default)]
        struct MakesNoise {
            sound: Option<SoundHandle>,
        }
        impl Game for MakesNoise {
            fn init(&mut self, ctx: &mut EngineCtx) {
                // A path that does not exist: silent mode decodes nothing, so the
                // load still succeeds and hands back a usable handle.
                self.sound = Some(ctx.audio().load("/stickshift-core/tests/absent.wav"));
            }
            fn update(&mut self, ctx: &mut EngineCtx, _dt: f32) {
                let sound = self.sound.expect("loaded in init");
                ctx.audio().play_once(sound, Volume(-6.0));
                ctx.audio().play_looping(sound, Volume(-12.0));
            }
            fn render(&mut self, _ctx: &mut EngineCtx) {}
        }

        let mut lp = Loop::new();
        let mut renderer = NullRenderer::new();
        let mut game = MakesNoise::default();
        assert!(lp.audio.is_silent(), "a fresh loop opens no audio device");

        lp.init_once(&mut game, &mut renderer);
        let step = Duration::from_secs_f64(f64::from(FIXED_DT));
        for _ in 0..5 {
            drive_frame(&mut lp, &mut game, &mut renderer, step);
        }

        let sound = game.sound.unwrap();
        assert_eq!(lp.audio.sound_count(), 1);
        assert_eq!(lp.audio.decode_count(), 0, "silent mode decodes nothing");
        assert_eq!(lp.audio.one_shots_of(sound), 5, "one per fixed step");
        // Five requests for the same looping sound, one loop: the layer's single
        // loop channel makes a doubled bed impossible from above the seam.
        assert_eq!(lp.audio.loop_starts(), 1);
        assert_eq!(lp.audio.looping(), Some(sound));
    }
}
