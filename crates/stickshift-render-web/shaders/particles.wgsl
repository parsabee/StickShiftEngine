// Copyright (c) 2026 Parsa Bagheri
//
// This software is released under the Apache-2.0 License.
//
// Particles: what the compute kernels (`particle_compute.wgsl`) and the draw
// (`particle_draw.wgsl`) both read. Prepended to each (`src/pipelines.rs`).
//
// A port of the particle section of `stickshift-render`'s
// `rasterization.metal`. Particles live only on the GPU, in one ring buffer of
// slots the CPU never reads back (`stickshift-render-shared`'s `particles`
// module is the CPU half: what to spawn, and which slots are live). Each frame
// runs `particle_update` over the particles already there, then
// `particle_spawn` over the frame's new ones, in a compute pass before the
// scene pass; the scene pass then draws the live slots as instanced quads,
// after the geometry and before the overlay.
//
// Some of Metal's names are WGSL reserved words (`meta`, `from`), so those
// fields are renamed here; their layout is the same.

/// One particle: 48 bytes. A dead particle has `age >= lifetime`.
struct Particle {
    /// `xyz` world position, `w` age in seconds.
    position_age: vec4<f32>,
    /// `xyz` velocity, `w` lifetime in seconds.
    velocity_life: vec4<f32>,
    /// `x` its emitter's slot, `y` its heading (as `f32` bits).
    tags: vec4<u32>,
}

/// One emitter's params. Mirrors the Rust `EmitterUniforms`, 128 bytes.
struct EmitterParams {
    /// Linear RGBA at the start of life.
    color_start: vec4<f32>,
    /// ... and at the end.
    color_end: vec4<f32>,
    /// `xyz` gravity, `w` drag.
    gravity_drag: vec4<f32>,
    /// Size at the start and the end, stretch, blend (`0` additive, `1` alpha).
    look: vec4<f32>,
    /// Height, bounce, friction, `1` if there is a floor.
    floor_params: vec4<f32>,
    /// `xyz` unit direction (emitter frame), `w` the cosine of the spread.
    direction_spread: vec4<f32>,
    /// Lifetime min and max, speed min and max.
    lifetime_speed: vec4<f32>,
    /// Spawn radius, share of the emitter's velocity, facing (`0` camera, `1`
    /// flat), unused.
    radius_inherit_facing: vec4<f32>,
}

/// A run of particles to spawn. Mirrors the Rust `SpawnBatch`, 80 bytes.
struct SpawnBatch {
    /// `xyz` the path's start, `w` the seconds into the frame it starts.
    path_start: vec4<f32>,
    /// `xyz` the path's end, `w` the span's length (`0` for a burst).
    path_end: vec4<f32>,
    /// The emitter's rotation, a quaternion `xyzw`.
    rotation: vec4<f32>,
    /// `xyz` the emitter's velocity.
    velocity: vec4<f32>,
    /// The emitter's slot, the first spawn index, the count, the seed.
    info: vec4<u32>,
}

/// The compute kernels' per-frame values. Mirrors the Rust `ParticleStep`.
struct ParticleStep {
    /// `xyz` the shift for the particles already there, `w` seconds.
    shift_dt: vec4<f32>,
    /// Their first slot and count; the ring's size; the spawn count.
    window: vec4<u32>,
    /// The first spawn slot, the batch count.
    spawn: vec4<u32>,
}

/// The draw's per-frame values. Mirrors the Rust `ParticleView`.
struct ParticleView {
    /// World to clip.
    view_projection: mat4x4<f32>,
    /// `xyz` the camera's position, `w` the blend drawn.
    camera: vec4<f32>,
    /// The first live slot, the count, the ring's size.
    window: vec4<u32>,
}

/// A 32-bit integer hash (PCG): the particles' random numbers come from hashing
/// a batch's seed with the particle's index, so the same batch spawns the same
/// particles.
fn pcg_hash(v: u32) -> u32 {
    let state = v * 747796405u + 2891336453u;
    let word = ((state >> ((state >> 28u) + 4u)) ^ state) * 277803737u;
    return (word >> 22u) ^ word;
}

/// The next random number in `[0, 1)` from `state`.
fn next_unit(state: ptr<function, u32>) -> f32 {
    *state = pcg_hash(*state);
    return f32(*state >> 8u) * (1.0 / 16777216.0);
}

/// `v` turned by the unit quaternion `q` (xyzw).
fn rotate_by(q: vec4<f32>, v: vec3<f32>) -> vec3<f32> {
    let t = 2.0 * cross(q.xyz, v);
    return v + q.w * t + cross(q.xyz, t);
}

/// Move a particle on `dt` seconds: drag, gravity, then the floor.
fn integrate(p: ptr<function, vec3<f32>>, v: ptr<function, vec3<f32>>, dt: f32, e: EmitterParams) {
    if (dt <= 0.0) {
        return;
    }
    *v *= exp(-e.gravity_drag.w * dt);
    *v += e.gravity_drag.xyz * dt;
    *p += *v * dt;
    let floor_y = e.floor_params.x;
    if (e.floor_params.w > 0.5 && (*p).y < floor_y && (*v).y < 0.0) {
        (*p).y = floor_y + (floor_y - (*p).y) * e.floor_params.y;
        (*v).y = -(*v).y * e.floor_params.y;
        let keep = 1.0 - e.floor_params.z;
        (*v).x *= keep;
        (*v).z *= keep;
    }
}
