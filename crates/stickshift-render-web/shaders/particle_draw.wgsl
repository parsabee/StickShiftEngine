// Copyright (c) 2026 Parsa Bagheri
//
// This software is released under the Apache-2.0 License.
//
// The particle draw: the live slots of the ring as instanced quads, in the
// scene pass after the geometry. Appended to the scene module after
// `particles.wgsl` (`src/pipelines.rs`), so it fogs with the scene's `light`
// (group 0). Its own group 1 starts at binding 1, clear of the lit pipelines'
// `draw` at group 1, binding 0, which shares the module.

@group(1) @binding(1) var<storage, read> particle_ring: array<Particle>;
@group(1) @binding(2) var<storage, read> emitter_table: array<EmitterParams>;
@group(1) @binding(3) var<uniform> particle_view: ParticleView;

struct ParticleOut {
    @builtin(position) position: vec4<f32>,
    /// Linear RGBA at this point of its life.
    @location(0) color: vec4<f32>,
    /// `-1..1` across the quad, for its soft edge.
    @location(1) corner: vec2<f32>,
    /// For fog.
    @location(2) view_dist: f32,
    /// For fog's height falloff.
    @location(3) world_y: f32,
}

/// One corner of one live particle's quad: facing the camera, or for an emitter
/// with a stretch, a streak along its motion (as seen from the camera) whose
/// head is the particle, or for a flat emitter, a square lying in the
/// horizontal plane turned to the heading it was made with. A dead particle, or
/// one drawn by the other blend, is put outside the clip volume so its quad
/// draws nothing.
@vertex
fn particle_vertex_main(
    @builtin(vertex_index) vid: u32,
    @builtin(instance_index) iid: u32,
) -> ParticleOut {
    var output: ParticleOut;
    output.position = vec4(0.0, 0.0, 2.0, 1.0);
    output.color = vec4(0.0);
    output.corner = vec2(0.0);
    output.view_dist = 0.0;
    output.world_y = 0.0;

    let part = particle_ring[(particle_view.window.x + iid) % particle_view.window.z];
    let age = part.position_age.w;
    let life = part.velocity_life.w;
    let e = emitter_table[part.tags.x];
    if (age >= life || abs(e.look.w - particle_view.camera.w) > 0.5) {
        return output;
    }
    let t = saturate(age / life);
    let size = mix(e.look.x, e.look.y, t);

    let p = part.position_age.xyz;
    let to_eye = particle_view.camera.xyz - p;
    let eye_dist = length(to_eye);
    var d = vec3(0.0, 0.0, 1.0);
    if (eye_dist > 1e-5) {
        d = to_eye / eye_dist;
    }
    let v = part.velocity_life.xyz;
    let crossing = v - d * dot(v, d);
    let crossing_speed = length(crossing);

    var along: vec3<f32>;
    var side: vec3<f32>;
    var streak = size;
    var centre = p;
    if (e.radius_inherit_facing.z > 0.5) {
        let heading = bitcast<f32>(part.tags.y);
        along = vec3(sin(heading), 0.0, -cos(heading));
        side = vec3(cos(heading), 0.0, sin(heading));
    } else if (e.look.z > 0.0 && crossing_speed > 1e-4) {
        along = crossing / crossing_speed;
        side = normalize(cross(d, along));
        streak = size + crossing_speed * e.look.z;
        centre = p - along * (streak - size) * 0.5;
    } else {
        let up = select(vec3(1.0, 0.0, 0.0), vec3(0.0, 1.0, 0.0), abs(d.y) < 0.99);
        side = normalize(cross(up, d));
        along = cross(d, side);
    }

    // The six corners of a quad, as two triangles.
    var corners = array<vec2<f32>, 6>(
        vec2(-1.0, -1.0), vec2(1.0, -1.0), vec2(1.0, 1.0),
        vec2(-1.0, -1.0), vec2(1.0, 1.0), vec2(-1.0, 1.0),
    );
    let corner = corners[vid];
    let world = centre + along * (corner.x * streak * 0.5) + side * (corner.y * size * 0.5);
    output.position = particle_view.view_projection * vec4(world, 1.0);
    output.color = mix(e.color_start, e.color_end, t);
    output.corner = corner;
    output.view_dist = length(world - particle_view.camera.xyz);
    output.world_y = world.y;
    return output;
}

/// How much of a particle's quad is lit at `corner`: full at its middle,
/// fading to nothing at its edges.
fn particle_shape(corner: vec2<f32>) -> f32 {
    return saturate(1.0 - corner.x * corner.x) * saturate(1.0 - corner.y * corner.y);
}

/// An additive particle: its colour, presented, scaled by its alpha, its shape
/// and how much fog is in front of it, added onto the frame (the blend adds
/// `rgb` and keeps the frame's alpha).
@fragment
fn particle_additive_fragment(fragment: ParticleOut) -> @location(0) vec4<f32> {
    let fade = fragment.color.a * particle_shape(fragment.corner)
        * (1.0 - fog_amount(fragment.view_dist, fragment.world_y));
    return vec4(present_color(fragment.color.rgb) * fade, 0.0);
}

/// An alpha particle: its colour fogged like the scene and presented, covering
/// the frame by its alpha and shape.
@fragment
fn particle_alpha_fragment(fragment: ParticleOut) -> @location(0) vec4<f32> {
    let color = apply_fog(fragment.color.rgb, fragment.view_dist, fragment.world_y);
    return vec4(present_color(color), fragment.color.a * particle_shape(fragment.corner));
}
