// Copyright (c) 2026 Parsa Bagheri
//
// This software is released under the Apache-2.0 License.
//
// The particle compute kernels: move the particles already in the ring on, then
// spawn the frame's new ones. After `particles.wgsl` (`src/pipelines.rs`).

@group(0) @binding(0) var<storage, read_write> particle_ring: array<Particle>;
@group(0) @binding(1) var<storage, read> emitter_table: array<EmitterParams>;
@group(0) @binding(2) var<uniform> particle_step: ParticleStep;
@group(0) @binding(3) var<storage, read> spawn_batches: array<SpawnBatch>;

/// Threads per workgroup (the Metal backend's `PARTICLE_THREADS`).
const PARTICLE_THREADS: u32 = 64u;

/// Move every particle already in the ring on by the frame's time, shifted
/// with the world. Dead particles are left as they are.
@compute @workgroup_size(PARTICLE_THREADS)
fn particle_update(@builtin(global_invocation_id) invocation: vec3<u32>) {
    let id = invocation.x;
    if (id >= particle_step.window.y) {
        return;
    }
    let slot = (particle_step.window.x + id) % particle_step.window.z;
    var part = particle_ring[slot];
    if (part.position_age.w >= part.velocity_life.w) {
        return;
    }
    var p = part.position_age.xyz + particle_step.shift_dt.xyz;
    var v = part.velocity_life.xyz;
    integrate(&p, &v, particle_step.shift_dt.w, emitter_table[part.tags.x]);
    part.position_age = vec4(p, part.position_age.w + particle_step.shift_dt.w);
    part.velocity_life = vec4(v, part.velocity_life.w);
    particle_ring[slot] = part;
}

/// Spawn the frame's new particles into the next slots of the ring: each
/// leaves from along its batch's path, within its emitter's radius and cone,
/// and is moved on by the part of the frame after it was born.
@compute @workgroup_size(PARTICLE_THREADS)
fn particle_spawn(@builtin(global_invocation_id) invocation: vec3<u32>) {
    let id = invocation.x;
    if (id >= particle_step.window.w) {
        return;
    }
    // The batch this particle is in: the last one starting at or before it.
    var lo = 0u;
    var hi = particle_step.spawn.y;
    while (hi - lo > 1u) {
        let mid = (lo + hi) / 2u;
        if (spawn_batches[mid].info.y <= id) {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    let batch = spawn_batches[lo];
    let e = emitter_table[batch.info.x];
    let index = id - batch.info.y;
    var state = pcg_hash(batch.info.w ^ pcg_hash(index));

    // When and where: spread evenly over the span and along the path.
    let along = (f32(index) + next_unit(&state)) / f32(max(batch.info.z, 1u));
    let born = batch.path_start.w + along * batch.path_end.w;
    var p = mix(batch.path_start.xyz, batch.path_end.xyz, along);
    let cos_ball = next_unit(&state) * 2.0 - 1.0;
    let sin_ball = sqrt(max(0.0, 1.0 - cos_ball * cos_ball));
    let ball_turn = next_unit(&state) * 6.28318530718;
    let ball = vec3(sin_ball * cos(ball_turn), cos_ball, sin_ball * sin(ball_turn));
    p += ball * pow(next_unit(&state), 1.0 / 3.0) * e.radius_inherit_facing.x;

    // Which way: evenly over the cone around the emitter's direction.
    let axis = e.direction_spread.xyz;
    let cos_theta = mix(1.0, e.direction_spread.w, next_unit(&state));
    let sin_theta = sqrt(max(0.0, 1.0 - cos_theta * cos_theta));
    let turn = next_unit(&state) * 6.28318530718;
    let helper = select(vec3(1.0, 0.0, 0.0), vec3(0.0, 1.0, 0.0), abs(axis.y) < 0.99);
    let across = normalize(cross(helper, axis));
    let dir = rotate_by(
        batch.rotation,
        axis * cos_theta + (across * cos(turn) + cross(axis, across) * sin(turn)) * sin_theta,
    );

    let speed = mix(e.lifetime_speed.z, e.lifetime_speed.w, next_unit(&state));
    var v = dir * speed + batch.velocity.xyz * e.radius_inherit_facing.y;
    let life = mix(e.lifetime_speed.x, e.lifetime_speed.y, next_unit(&state));
    let age = max(particle_step.shift_dt.w - born, 0.0);
    integrate(&p, &v, age, e);

    // The heading the emitter pointed along, for a flat particle: the way
    // `(sin h, 0, -cos h)` points, as a turn from `-Z` toward `+X`.
    let pointing = rotate_by(batch.rotation, axis);
    var heading = 0.0;
    if (length(pointing.xz) > 1e-6) {
        heading = atan2(pointing.x, -pointing.z);
    }

    var part: Particle;
    part.position_age = vec4(p, age);
    part.velocity_life = vec4(v, life);
    part.tags = vec4(batch.info.x, bitcast<u32>(heading), 0u, 0u);
    particle_ring[(particle_step.spawn.x + id) % particle_step.window.z] = part;
}
