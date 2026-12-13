// Copyright (c) 2026 Parsa Bagheri
//
// This software is released under the Apache-2.0 License.

//! The scenarios: fixed workloads, each a [`Game`] the harness runs through the
//! engine loop.
//!
//! Every scenario is deterministic: the same frames do the same work in every
//! round and every run, so two runs differ only in how fast the engine did it.
//! **Changing what a scenario does changes its numbers**, so bump its `version`
//! whenever you do, and do it in a pull request of its own: `compare` refuses
//! to set two versions side by side.

use stickshift_core::{EngineCtx, Game, GraphicsSettings, Renderer, Scene, StreamingConfig};
use stickshift_ecs::{DynamicTag, PhysicsBodyComponent, TransformComponent};
use stickshift_math::glam::{Mat4, Quat, Vec3};
use stickshift_math::Transform;
use stickshift_render_api::{
    ColorSpace, EmitterHandle, EmitterParams, Light, MaterialParams, MeshData, MeshHandle,
    ParticleBlend, PipelineDescriptor, PipelineHandle, PipelineKind, ShadowQuality, TextureData,
    TextureHandle,
};

/// A scenario's game, plus what the harness needs from it besides the game hooks.
pub trait Workload: Game {
    /// Counts that describe this frame's work, beyond what the renderer counts.
    fn counters(&self, scene: &Scene, out: &mut Vec<(&'static str, f64)>) {
        let _ = (scene, out);
    }

    /// Free every GPU resource the scenario made, leaving the renderer as it
    /// found it for the next scenario.
    fn teardown(&mut self, renderer: &mut dyn Renderer);
}

/// A scenario: its name, version and how to build it.
pub struct Spec {
    /// The name reports and `--only` use.
    pub name: &'static str,
    /// Bumped whenever the workload changes.
    pub version: u32,
    /// What it exercises, in a line.
    pub about: &'static str,
    /// The graphics settings it runs with.
    pub graphics: GraphicsSettings,
    /// Make a fresh one for a round.
    pub build: fn() -> Box<dyn Workload>,
}

/// Every scenario, in run order.
#[must_use]
pub fn all() -> Vec<Spec> {
    let shadows = |shadows| GraphicsSettings {
        shadows,
        ..GraphicsSettings::default()
    };
    vec![
        Spec {
            name: "cubes-100",
            version: 1,
            about: "100 cubes, half textured, under the sun with shadows",
            graphics: shadows(ShadowQuality::High),
            build: || Box::new(Grid::new(100, Shape::Cube, 0, 0)),
        },
        Spec {
            name: "cubes-1000",
            version: 1,
            about: "1,000 cubes with shadows",
            graphics: shadows(ShadowQuality::High),
            build: || Box::new(Grid::new(1000, Shape::Cube, 0, 0)),
        },
        Spec {
            name: "cubes-1000-no-shadows",
            version: 1,
            about: "1,000 cubes, shadows off",
            graphics: shadows(ShadowQuality::Off),
            build: || Box::new(Grid::new(1000, Shape::Cube, 0, 0)),
        },
        Spec {
            name: "cubes-1000-lights-256",
            version: 1,
            about: "1,000 cubes and 256 point lights, binned every frame",
            graphics: shadows(ShadowQuality::High),
            build: || Box::new(Grid::new(1000, Shape::Cube, 256, 0)),
        },
        Spec {
            name: "cubes-1000-particles-60k",
            version: 1,
            about: "1,000 cubes and 60,000 live particles",
            graphics: shadows(ShadowQuality::High),
            build: || Box::new(Grid::new(1000, Shape::Cube, 0, 60_000)),
        },
        Spec {
            name: "cubes-5000",
            version: 1,
            about: "5,000 cubes with shadows: draw-call bound",
            graphics: shadows(ShadowQuality::High),
            build: || Box::new(Grid::new(5000, Shape::Cube, 0, 0)),
        },
        Spec {
            name: "spheres-16-dense",
            version: 1,
            about: "16 spheres of 65,536 triangles each: 1M triangles",
            graphics: shadows(ShadowQuality::High),
            build: || Box::new(Grid::new(16, Shape::Sphere { segments: 256 }, 0, 0)),
        },
        Spec {
            name: "physics-1000",
            version: 1,
            about: "1,000 boxes falling onto the ground and piling up, drawn",
            graphics: shadows(ShadowQuality::High),
            build: || Box::new(Pile::new(1000)),
        },
        Spec {
            name: "ecs-20k",
            version: 1,
            about: "20,000 entities moved and turned every update; nothing drawn",
            graphics: shadows(ShadowQuality::High),
            build: || Box::new(Swarm::new(20_000)),
        },
        Spec {
            name: "streaming",
            version: 1,
            about: "a road streamed past at 40 m/s: spawn, despawn, rebase, crates, lamps",
            graphics: shadows(ShadowQuality::High),
            build: || Box::new(Road::new()),
        },
    ]
}

// --- Shared GPU assets ---------------------------------------------------------

/// What a scenario draws a mesh as.
#[derive(Clone, Copy)]
enum Shape {
    /// A unit cube: 12 triangles.
    Cube,
    /// A unit-diameter UV sphere of `segments` x `segments / 2` quads.
    Sphere { segments: u32 },
}

/// The same shape on both built-in pipelines, the pipelines, and a checker
/// texture: what every scenario draws with.
struct Kit {
    plain_mesh: MeshHandle,
    textured_mesh: MeshHandle,
    plain: PipelineHandle,
    textured: PipelineHandle,
    texture: TextureHandle,
    triangles: u32,
}

impl Kit {
    fn new(renderer: &mut dyn Renderer, shape: Shape) -> Self {
        let (positions, normals, uvs, indices) = match shape {
            Shape::Cube => cube(),
            Shape::Sphere { segments } => sphere(segments),
        };
        let plain_mesh = renderer.create_mesh(&MeshData {
            vertices: &interleave(&positions, &normals, |_| vec![0.8, 0.8, 0.8]),
            indices: &indices,
            layout: PipelineKind::VertexColor.vertex_layout(),
        });
        let textured_mesh = renderer.create_mesh(&MeshData {
            vertices: &interleave(&positions, &normals, |i| uvs[i].to_vec()),
            indices: &indices,
            layout: PipelineKind::Textured.vertex_layout(),
        });
        let plain = renderer.create_pipeline(&PipelineDescriptor::new(PipelineKind::VertexColor));
        let textured = renderer.create_pipeline(&PipelineDescriptor::new(PipelineKind::Textured));
        let texture = renderer.create_texture(&TextureData {
            width: 256,
            height: 256,
            rgba8: &checker_texture(),
            color_space: ColorSpace::Srgb,
        });
        Self {
            plain_mesh,
            textured_mesh,
            plain,
            textured,
            texture,
            triangles: indices.len() as u32 / 3,
        }
    }

    fn destroy(&self, renderer: &mut dyn Renderer) {
        renderer.destroy_mesh(self.plain_mesh);
        renderer.destroy_mesh(self.textured_mesh);
        renderer.destroy_texture(self.texture);
        renderer.destroy_pipeline(self.plain);
        renderer.destroy_pipeline(self.textured);
    }

    /// Draw `models` with the plain pipeline.
    fn draw_plain(&self, renderer: &mut dyn Renderer, models: impl Iterator<Item = Mat4>) {
        renderer.set_pipeline(self.plain);
        let material = MaterialParams::default();
        for model in models {
            renderer.draw_mesh_matrix(self.plain_mesh, model, &material);
        }
    }

    /// Draw `models` with the textured pipeline and the checker.
    fn draw_textured(&self, renderer: &mut dyn Renderer, models: impl Iterator<Item = Mat4>) {
        renderer.set_pipeline(self.textured);
        renderer.bind_texture(self.texture);
        let material = MaterialParams::default();
        for model in models {
            renderer.draw_mesh_matrix(self.textured_mesh, model, &material);
        }
    }
}

/// Point the engine's camera from `eye` at `target`, seeing out to `far`.
fn look(ctx: &mut EngineCtx, eye: Vec3, target: Vec3, far: f32) {
    let camera = ctx.camera_mut();
    camera.set_fov_y(50f32.to_radians());
    camera.set_clip_planes(0.5, far);
    camera.set_position(eye);
    camera.set_target(target);
}

// --- Grid: the renderer scenarios ----------------------------------------------

/// A square grid of meshes, half untextured and half textured, grouped by
/// pipeline as a game would draw them; optionally point lights over it and
/// particles thrown up from it. The renderer benchmark's scenes, run through the
/// engine loop.
struct Grid {
    draws: u32,
    shape: Shape,
    light_count: u32,
    particles: u32,
    kit: Option<Kit>,
    models: Vec<Mat4>,
    lights: Vec<Light>,
    emitter: Option<EmitterHandle>,
}

impl Grid {
    fn new(draws: u32, shape: Shape, light_count: u32, particles: u32) -> Self {
        Self {
            draws,
            shape,
            light_count,
            particles,
            kit: None,
            models: Vec::new(),
            lights: Vec::new(),
            emitter: None,
        }
    }
}

impl Game for Grid {
    fn init(&mut self, ctx: &mut EngineCtx) {
        self.kit = Some(Kit::new(ctx.renderer(), self.shape));
        let side = (self.draws as f32).sqrt().ceil() as u32;
        let spacing = match self.shape {
            Shape::Cube => 2.5,
            Shape::Sphere { .. } => 3.0,
        };
        let extent = side as f32 * spacing;
        self.models = (0..self.draws)
            .map(|i| {
                let (x, z) = ((i % side) as f32, (i / side) as f32);
                Mat4::from_rotation_translation(
                    Quat::from_rotation_y(i as f32 * 0.37),
                    Vec3::new(
                        (x - side as f32 / 2.0) * spacing,
                        0.0,
                        (z - side as f32 / 2.0) * spacing,
                    ),
                )
            })
            .collect();
        let eye = Vec3::new(0.0, extent * 0.55 + 4.0, extent * 0.75 + 6.0);
        look(ctx, eye, Vec3::ZERO, extent * 4.0);

        // Lights on a grid over the meshes, a little above them, each reaching
        // about two cells in every direction.
        let per_side = (self.light_count as f32).sqrt().ceil().max(1.0) as u32;
        let cell = extent / per_side as f32;
        self.lights = (0..self.light_count)
            .map(|i| {
                let (x, z) = ((i % per_side) as f32 + 0.5, (i / per_side) as f32 + 0.5);
                let hue = i as f32 * 0.37;
                Light::point(
                    Vec3::new(x * cell - extent / 2.0, 1.5, z * cell - extent / 2.0),
                    [
                        0.6 + 0.4 * hue.sin().abs(),
                        0.6 + 0.4 * (hue * 1.3).cos().abs(),
                        0.7,
                    ],
                    8.0,
                    spacing * 2.5,
                )
            })
            .collect();

        // Sparks thrown up over the grid and falling back, each living a
        // second, so the rate is the number alive once the warm-up has filled it.
        if self.particles > 0 {
            let renderer = ctx.renderer();
            let emitter = renderer.create_emitter(&EmitterParams {
                rate: self.particles as f32,
                lifetime: [1.0, 1.0],
                speed: [2.0, 6.0],
                spread_deg: 60.0,
                radius: extent * 0.4,
                gravity: Vec3::new(0.0, -9.8, 0.0),
                drag: 0.5,
                size: [0.08, 0.03],
                color: [[3.0, 1.6, 0.5, 1.0], [1.2, 0.3, 0.05, 0.0]],
                stretch: 0.03,
                blend: ParticleBlend::Additive,
                ..EmitterParams::default()
            });
            renderer.place_emitter(emitter, &Transform::identity(), Vec3::ZERO);
            self.emitter = Some(emitter);
        }
    }

    fn update(&mut self, _ctx: &mut EngineCtx, _dt: f32) {}

    fn render(&mut self, ctx: &mut EngineCtx) {
        let kit = self.kit.as_ref().expect("initialized");
        let renderer = ctx.renderer();
        for light in &self.lights {
            renderer.add_light(light);
        }
        let half = self.models.len() / 2;
        kit.draw_plain(renderer, self.models[..half].iter().copied());
        kit.draw_textured(renderer, self.models[half..].iter().copied());
    }
}

impl Workload for Grid {
    fn counters(&self, _scene: &Scene, out: &mut Vec<(&'static str, f64)>) {
        let triangles = self.kit.as_ref().map_or(0, |k| k.triangles);
        out.push(("triangles", f64::from(self.draws * triangles)));
    }

    fn teardown(&mut self, renderer: &mut dyn Renderer) {
        if let Some(emitter) = self.emitter.take() {
            renderer.destroy_emitter(emitter);
            // Let its last particles die before the next scenario.
            renderer.advance_particles(2.0);
            renderer.begin_frame();
            renderer.submit();
        }
        if let Some(kit) = self.kit.take() {
            kit.destroy(renderer);
        }
    }
}

// --- Pile: physics -------------------------------------------------------------

/// Boxes dropped in a lattice onto a ground slab: they fall, collide and pile
/// up over the run, every one an ECS entity with a dynamic body the scene syncs.
struct Pile {
    count: u32,
    kit: Option<Kit>,
    ground: Mat4,
}

impl Pile {
    const GROUND_HALF: Vec3 = Vec3::new(30.0, 0.5, 30.0);

    fn new(count: u32) -> Self {
        Self {
            count,
            kit: None,
            ground: Mat4::from_scale_rotation_translation(
                Self::GROUND_HALF * 2.0,
                Quat::IDENTITY,
                Vec3::new(0.0, -0.5, 0.0),
            ),
        }
    }
}

impl Game for Pile {
    fn init(&mut self, ctx: &mut EngineCtx) {
        self.kit = Some(Kit::new(ctx.renderer(), Shape::Cube));
        let scene = ctx.scene_mut();
        let ground = scene
            .physics_mut()
            .create_static_body(Transform::from_position(Vec3::new(0.0, -0.5, 0.0)));
        scene
            .physics_mut()
            .add_box_collider(ground, Self::GROUND_HALF);

        let side = (self.count as f32).cbrt().ceil() as u32;
        for i in 0..self.count {
            let (x, y, z) = (i % side, i / (side * side), (i / side) % side);
            let transform = Transform::from_position_rotation(
                Vec3::new(
                    (x as f32 - side as f32 / 2.0) * 1.3 + (y % 2) as f32 * 0.3,
                    3.0 + y as f32 * 1.4,
                    (z as f32 - side as f32 / 2.0) * 1.3,
                ),
                Quat::from_euler(
                    stickshift_math::glam::EulerRot::XYZ,
                    i as f32 * 0.31,
                    i as f32 * 0.17,
                    0.0,
                ),
            );
            let body = scene.physics_mut().create_dynamic_body(transform);
            scene.physics_mut().add_box_collider(body, Vec3::splat(0.5));
            scene.world_mut().spawn((
                TransformComponent::new(transform),
                PhysicsBodyComponent::new(body),
                DynamicTag,
            ));
        }
        look(
            ctx,
            Vec3::new(0.0, 22.0, 34.0),
            Vec3::new(0.0, 4.0, 0.0),
            200.0,
        );
    }

    fn update(&mut self, _ctx: &mut EngineCtx, _dt: f32) {}

    fn render(&mut self, ctx: &mut EngineCtx) {
        let kit = self.kit.as_ref().expect("initialized");
        let models: Vec<Mat4> = ctx
            .world()
            .query::<(&TransformComponent, &DynamicTag)>()
            .iter()
            .map(|(_, (t, _))| t.transform.to_matrix())
            .collect();
        let renderer = ctx.renderer();
        kit.draw_plain(renderer, std::iter::once(self.ground));
        kit.draw_textured(renderer, models.into_iter());
    }
}

impl Workload for Pile {
    fn counters(&self, _scene: &Scene, out: &mut Vec<(&'static str, f64)>) {
        out.push(("bodies", f64::from(self.count)));
    }

    fn teardown(&mut self, renderer: &mut dyn Renderer) {
        if let Some(kit) = self.kit.take() {
            kit.destroy(renderer);
        }
    }
}

// --- Swarm: ECS ----------------------------------------------------------------

/// How a swarm entity moves.
struct Motion {
    velocity: Vec3,
    spin: f32,
}

/// Entities moved and turned by a query every update, wrapping round a box: the
/// ECS alone, with nothing drawn.
struct Swarm {
    count: u32,
}

impl Swarm {
    const HALF: f32 = 50.0;

    fn new(count: u32) -> Self {
        Self { count }
    }
}

impl Game for Swarm {
    fn init(&mut self, ctx: &mut EngineCtx) {
        let world = ctx.world_mut();
        for i in 0..self.count {
            let f = i as f32;
            let position = Vec3::new(
                (f * 0.618).fract() * 2.0 - 1.0,
                (f * 0.414).fract() * 2.0 - 1.0,
                (f * 0.732).fract() * 2.0 - 1.0,
            ) * Self::HALF;
            world.spawn((
                TransformComponent::from_position(position),
                Motion {
                    velocity: Vec3::new((f * 0.3).sin(), (f * 0.7).cos(), (f * 1.1).sin()) * 5.0,
                    spin: (f * 0.13).sin() * 3.0,
                },
            ));
        }
    }

    fn update(&mut self, ctx: &mut EngineCtx, dt: f32) {
        for (_e, (transform, motion)) in ctx
            .world_mut()
            .query_mut::<(&mut TransformComponent, &Motion)>()
        {
            let t = &mut transform.transform;
            t.position += motion.velocity * dt;
            // Wrap round the box, so the swarm never thins out.
            t.position = (t.position + Vec3::splat(Self::HALF))
                .rem_euclid(Vec3::splat(Self::HALF * 2.0))
                - Vec3::splat(Self::HALF);
            t.rotation = (t.rotation * Quat::from_rotation_y(motion.spin * dt)).normalize();
        }
    }

    fn render(&mut self, _ctx: &mut EngineCtx) {}
}

impl Workload for Swarm {
    fn counters(&self, scene: &Scene, out: &mut Vec<(&'static str, f64)>) {
        out.push(("entities", f64::from(scene.world().len())));
    }

    fn teardown(&mut self, _renderer: &mut dyn Renderer) {}
}

// --- Road: streaming -----------------------------------------------------------

/// What a streamed road entity is.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Part {
    /// A slab of road, with a static collider.
    Slab,
    /// A lamp post at the roadside; its lamp lights the road at night.
    Lamp,
    /// A crate dropped on the road, with a dynamic body.
    Crate,
    /// Scenery beside the road.
    Prop,
}

/// A road streamed past the camera at 40 m/s, the way an endless driving game
/// uses the engine: slots spawned ahead and despawned behind, a floating-origin
/// rebase every kilometre, crates falling onto the road, and lamps lighting it.
struct Road {
    kit: Option<Kit>,
    focus: Vec3,
}

impl Road {
    const SPEED: f32 = 40.0;
    const SLAB: f32 = 4.0;
    const SLAB_HALF: Vec3 = Vec3::new(5.0, 0.25, Self::SLAB / 2.0);
    /// Lamps lit at once: the nearest ones ahead.
    const LIT: usize = 64;

    fn new() -> Self {
        Self {
            kit: None,
            focus: Vec3::ZERO,
        }
    }

    fn scale(part: Part) -> Vec3 {
        match part {
            Part::Slab => Self::SLAB_HALF * 2.0,
            Part::Lamp => Vec3::new(0.2, 6.0, 0.2),
            Part::Crate => Vec3::ONE,
            Part::Prop => Vec3::new(2.0, 3.0, 2.0),
        }
    }
}

impl Game for Road {
    fn init(&mut self, ctx: &mut EngineCtx) {
        self.kit = Some(Kit::new(ctx.renderer(), Shape::Cube));
        ctx.scene_mut().set_config(StreamingConfig {
            axis: Vec3::NEG_Z,
            spawn_interval: Self::SLAB,
            spawn_ahead: 240.0,
            despawn_behind: 24.0,
            rebase_threshold: 1000.0,
        });
    }

    fn update(&mut self, ctx: &mut EngineCtx, dt: f32) {
        self.focus += Vec3::NEG_Z * Self::SPEED * dt;
        let scene = ctx.scene_mut();
        scene.stream(self.focus, |cx| {
            let slot = cx.slot;
            let at = cx.position;
            let slab = cx
                .physics
                .create_static_body(Transform::from_position(at - Vec3::Y * 0.25));
            cx.physics.add_box_collider(slab, Self::SLAB_HALF);
            let e = cx.world.spawn((
                TransformComponent::from_position(at - Vec3::Y * 0.25),
                PhysicsBodyComponent::new(slab),
                Part::Slab,
            ));
            cx.spawned(e);
            // Lamps every other slot, on alternating sides.
            if slot % 2 == 0 {
                let side = if slot % 4 == 0 { -6.0 } else { 6.0 };
                let e = cx.world.spawn((
                    TransformComponent::from_position(at + Vec3::new(side, 3.0, 0.0)),
                    Part::Lamp,
                ));
                cx.spawned(e);
            }
            // Scenery on both sides.
            for side in [-14.0, 14.0] {
                let e = cx.world.spawn((
                    TransformComponent::from_position(at + Vec3::new(side, 1.5, 0.0)),
                    Part::Prop,
                ));
                cx.spawned(e);
            }
            // A crate dropped on the road every third slot.
            if slot % 3 == 0 {
                let x = ((slot as f32) * 1.7).sin() * 3.0;
                let transform = Transform::from_position(at + Vec3::new(x, 4.0, 0.0));
                let body = cx.physics.create_dynamic_body(transform);
                cx.physics.add_box_collider(body, Vec3::splat(0.5));
                let e = cx.world.spawn((
                    TransformComponent::new(transform),
                    PhysicsBodyComponent::new(body),
                    DynamicTag,
                    Part::Crate,
                ));
                cx.spawned(e);
            }
        });
        let shift = scene.maybe_rebase(self.focus);
        self.focus += shift;
        let eye = self.focus + Vec3::new(0.0, 5.0, 12.0);
        look(ctx, eye, self.focus + Vec3::NEG_Z * 20.0, 400.0);
    }

    fn render(&mut self, ctx: &mut EngineCtx) {
        let kit = self.kit.as_ref().expect("initialized");
        let mut plain = Vec::new();
        let mut textured = Vec::new();
        let mut lamps = Vec::new();
        for (_e, (t, part)) in ctx.world().query::<(&TransformComponent, &Part)>().iter() {
            let model = Mat4::from_scale_rotation_translation(
                Self::scale(*part),
                t.transform.rotation,
                t.transform.position,
            );
            match part {
                Part::Slab | Part::Prop => plain.push(model),
                Part::Crate => textured.push(model),
                Part::Lamp => {
                    plain.push(model);
                    let ahead = (self.focus - t.transform.position).dot(Vec3::Z);
                    if ahead > -10.0 {
                        lamps.push((ahead, t.transform.position + Vec3::Y * 3.2));
                    }
                }
            }
        }
        lamps.sort_by(|a, b| a.0.total_cmp(&b.0));
        let renderer = ctx.renderer();
        for (_, at) in lamps.iter().take(Self::LIT) {
            renderer.add_light(&Light::point(*at, [1.0, 0.8, 0.55], 12.0, 14.0));
        }
        kit.draw_plain(renderer, plain.into_iter());
        kit.draw_textured(renderer, textured.into_iter());
    }
}

impl Workload for Road {
    fn counters(&self, scene: &Scene, out: &mut Vec<(&'static str, f64)>) {
        out.push(("entities", f64::from(scene.world().len())));
        out.push(("streamed", scene.streamed_count() as f64));
        out.push(("rebases", scene.rebase_count() as f64));
    }

    fn teardown(&mut self, renderer: &mut dyn Renderer) {
        if let Some(kit) = self.kit.take() {
            kit.destroy(renderer);
        }
    }
}

// --- Geometry ------------------------------------------------------------------

/// `[pos, normal, extra]` vertices as bytes, `extra` per vertex index.
fn interleave(
    positions: &[[f32; 3]],
    normals: &[[f32; 3]],
    extra: impl Fn(usize) -> Vec<f32>,
) -> Vec<u8> {
    let mut bytes = Vec::new();
    for (i, (p, n)) in positions.iter().zip(normals).enumerate() {
        for f in p.iter().chain(n).copied().chain(extra(i)) {
            bytes.extend_from_slice(&f.to_ne_bytes());
        }
    }
    bytes
}

type Geometry = (Vec<[f32; 3]>, Vec<[f32; 3]>, Vec<[f32; 2]>, Vec<u32>);

/// A unit cube with per-face normals and UVs.
fn cube() -> Geometry {
    let (mut positions, mut normals, mut uvs, mut indices) = (vec![], vec![], vec![], vec![]);
    for (normal, up) in [
        (Vec3::X, Vec3::Y),
        (Vec3::NEG_X, Vec3::Y),
        (Vec3::Y, Vec3::Z),
        (Vec3::NEG_Y, Vec3::Z),
        (Vec3::Z, Vec3::Y),
        (Vec3::NEG_Z, Vec3::Y),
    ] {
        let right = up.cross(normal);
        let base = positions.len() as u32;
        for (u, v) in [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)] {
            let p = (normal + right * (u * 2.0 - 1.0) + up * (v * 2.0 - 1.0)) * 0.5;
            positions.push(p.to_array());
            normals.push(normal.to_array());
            uvs.push([u, v]);
        }
        indices.extend([base, base + 1, base + 2, base, base + 2, base + 3]);
    }
    (positions, normals, uvs, indices)
}

/// A unit-diameter UV sphere of `segments` x `segments / 2` quads.
fn sphere(segments: u32) -> Geometry {
    let rings = segments / 2;
    let (mut positions, mut normals, mut uvs, mut indices) = (vec![], vec![], vec![], vec![]);
    for r in 0..=rings {
        let v = r as f32 / rings as f32;
        let theta = v * std::f32::consts::PI;
        for s in 0..=segments {
            let u = s as f32 / segments as f32;
            let phi = u * std::f32::consts::TAU;
            let n = Vec3::new(
                theta.sin() * phi.cos(),
                theta.cos(),
                theta.sin() * phi.sin(),
            );
            positions.push((n * 0.5).to_array());
            normals.push(n.to_array());
            uvs.push([u, v]);
        }
    }
    let row = segments + 1;
    for r in 0..rings {
        for s in 0..segments {
            let (a, b) = (r * row + s, (r + 1) * row + s);
            indices.extend([a, b, a + 1, a + 1, b, b + 1]);
        }
    }
    (positions, normals, uvs, indices)
}

/// A 256 x 256 sRGB checkerboard.
fn checker_texture() -> Vec<u8> {
    (0..256u32 * 256)
        .flat_map(|i| {
            let (x, y) = (i % 256 / 32, i / 256 / 32);
            if (x + y).is_multiple_of(2) {
                [220, 220, 220, 255]
            } else {
                [60, 90, 140, 255]
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scenario_names_are_distinct_and_flag_safe() {
        let specs = all();
        let mut names: Vec<_> = specs.iter().map(|s| s.name).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), specs.len());
        for name in names {
            assert!(
                name.chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'),
                "{name}"
            );
        }
    }

    #[test]
    fn meshes_have_the_triangles_they_claim() {
        assert_eq!(cube().3.len() / 3, 12);
        assert_eq!(sphere(256).3.len() / 3, 256 * 128 * 2);
    }
}
