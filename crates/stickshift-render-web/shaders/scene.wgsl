// Copyright (c) 2026 Parsa Bagheri
//
// This software is released under the Apache-2.0 License.
//
// The scene shaders of the WebGPU backend: the gradient sky with its sun,
// rainbow and lightning; the two lit pipelines (vertex colour and textured),
// with the sun's shadow map, clustered point and spot lights, clear coat,
// emission and height fog; and the depth-only shadow pass.
//
// A port of `stickshift-render`'s `rasterization.metal`, function for function
// and constant for constant, so both backends shade a frame the same way. The
// reasoning behind each constant and formula is written up there and in
// `stickshift-render-shared` (`shadow.rs`, `lights.rs`); this file repeats only
// what differs in WGSL. A change to the look changes both files.
//
// Bindings (`src/pipelines.rs` builds the matching layouts):
//   group 0, the frame: the light block, the sky effects, the shadow map, and
//            the frame's binned lights. The shadow pass binds only the light
//            block here, since it renders into the shadow map.
//   group 1, the draw: its transforms, emission, clear coat and base colour, at
//            a dynamic offset into one buffer of 256-byte slots.
//   group 2, the textured pipeline's base-colour texture and sampler.

// ============================================================================
// Uniforms
// ============================================================================

/// One draw's uniforms: the Rust `Uniforms` (208 bytes) followed by the
/// textured pipeline's `MaterialUniforms` (16 bytes), in one 256-byte slot.
struct Draw {
    model_view_projection: mat4x4<f32>,
    model: mat4x4<f32>,
    normal_matrix: mat4x4<f32>,
    /// xyz: linear emissive colour, added after lighting; w: clear coat.
    emissive: vec4<f32>,
    /// Linear RGBA multiplied with the texture (textured draws only).
    base_color_factor: vec4<f32>,
};

/// The frame's light block: the Rust `LightUniforms`, byte for byte, 256 bytes.
///
/// LAYOUT: a WGSL `vec3<f32>` is 16-byte aligned but 12 bytes long, so a scalar
/// after one packs into its last four bytes. Every `vec3` here is therefore
/// followed by an explicit pad, matching the Rust struct's (which matches MSL's
/// 16-byte `float3`).
struct Light {
    direction: vec3<f32>,
    _pad1: f32,
    color: vec3<f32>,
    _pad2: f32,
    ambient_intensity: f32,
    diffuse_intensity: f32,
    specular_intensity: f32,
    shininess: f32,
    sky_top_color: vec3<f32>,
    _pad3: f32,
    sky_horizon_color: vec3<f32>,
    _pad4: f32,
    fog_density: f32,
    fog_start: f32,
    fog_height: f32,
    fog_falloff: f32,
    shadow_depth_bias: f32,
    shadow_receiver_slope_cap: f32,
    shadow_distance: f32,
    shadow_strength: f32,
    camera_position: vec3<f32>,
    _pad5: f32,
    inverse_view_projection: mat4x4<f32>,
    light_view_projection: mat4x4<f32>,
};

/// The sky pass's rainbow and bolt: the Rust `SkyUniforms`, 48 bytes.
struct SkyEffects {
    /// xyz: unit vector toward the bow's centre; w: strength (0 = none).
    rainbow: vec4<f32>,
    /// xyz: unit vector along the horizon to its bearing; w: height, radians.
    bolt: vec4<f32>,
    /// rgb: its light (0 = none); w: its seed.
    bolt_light: vec4<f32>,
};

/// One point or spot light: the Rust `GpuLight`, 64 bytes.
struct LocalLight {
    /// xyz world position, w = 1 / range^2.
    position_inv_range_sq: vec4<f32>,
    /// xyz colour * intensity (linear).
    radiance: vec4<f32>,
    /// xyz unit direction the light travels, w = cos(outer).
    spot_direction: vec4<f32>,
    /// x = cos(inner), y = 1 for a spot, 0 for a point.
    spot_params: vec4<f32>,
};

/// The frame's cluster header: the Rust `ClusterInfo`, 32 bytes.
struct ClusterInfo {
    /// Tiles per pixel (x, y), slice scale, slice bias.
    tile_and_slice: vec4<f32>,
    /// x = lights uploaded this frame (0: skip the loop).
    counts: vec4<u32>,
};

@group(0) @binding(0) var<uniform> light: Light;
@group(0) @binding(1) var<uniform> fx: SkyEffects;
@group(0) @binding(2) var shadow_map: texture_depth_2d;
@group(0) @binding(3) var<uniform> cluster_info: ClusterInfo;
@group(0) @binding(4) var<storage, read> lights: array<LocalLight>;
@group(0) @binding(5) var<storage, read> clusters: array<vec2<u32>>;
/// The cluster lists' light indices: 16-bit, two to a word (WGSL has no u16),
/// low half first. See `light_index`.
@group(0) @binding(6) var<storage, read> light_indices: array<u32>;

@group(1) @binding(0) var<uniform> draw: Draw;

@group(2) @binding(0) var base_color: texture_2d<f32>;
@group(2) @binding(1) var base_color_sampler: sampler;

// ============================================================================
// Tuning (each mirrors the constant of the same name in rasterization.metal)
// ============================================================================

const PI: f32 = 3.14159265358979;

const SUN_DISC_COS_INNER: f32 = 0.99997;
const SUN_DISC_COS_OUTER: f32 = 0.99986;
const SUN_GLOW_COS: f32 = 0.95106;
const SUN_DISC_GAIN: f32 = 12.0;
const SUN_GLOW_GAIN: f32 = 0.55;
const SKY_HORIZON_BAND: f32 = 0.14;

const COAT_F0: f32 = 0.04;
const COAT_GROUND: f32 = 0.25;
const COAT_HORIZON_BLEND: f32 = 0.04;
const COAT_SHININESS: f32 = 160.0;
const COAT_GLINT: f32 = 0.8;

/// Mirrors `SHADOW_FADE_FRACTION` in `stickshift-render-shared`'s `shadow.rs`.
const SHADOW_FADE_FRACTION: f32 = 0.2;

/// Mirror `stickshift-render-shared`'s `lights.rs`.
const CLUSTER_TILES_X: u32 = 16u;
const CLUSTER_TILES_Y: u32 = 9u;
const CLUSTER_SLICES: u32 = 24u;
/// `LIGHT_MIN_DISTANCE` in `stickshift-render-api`, squared.
const LIGHT_MIN_DISTANCE_SQ: f32 = 0.01;

/// Whether the shadow pass clamps casters' depth in the vertex stage. Set when
/// the device lacks `DEPTH_CLIP_CONTROL`, which the pipeline otherwise uses to
/// clamp per fragment, as Metal's `MTLDepthClipModeClamp` does.
override CLAMP_SHADOW_DEPTH: bool = false;

// ============================================================================
// Distance fog
// ============================================================================

/// How much fog stands between the eye and a point `view_dist` away at height
/// `world_y`: exponential-squared in distance, attenuated by world height.
fn fog_amount(view_dist: f32, world_y: f32) -> f32 {
    if (light.fog_density <= 0.0) {
        return 0.0;
    }
    let d = max(view_dist - light.fog_start, 0.0) * light.fog_density;
    var fog = 1.0 - exp(-d * d);
    if (light.fog_falloff > 0.0) {
        fog *= exp(-max(world_y - light.fog_height, 0.0) / light.fog_falloff);
    }
    return clamp(fog, 0.0, 1.0);
}

/// `color` fogged toward the horizon colour. Linear in, linear out.
fn apply_fog(color: vec3<f32>, view_dist: f32, world_y: f32) -> vec3<f32> {
    if (light.fog_density <= 0.0) {
        return color;
    }
    return mix(color, light.sky_horizon_color, fog_amount(view_dist, world_y));
}

// ============================================================================
// Shadow map
// ============================================================================

/// The shadow pass: model -> world -> light clip, depth only.
@vertex
fn shadow_vertex_main(@location(0) position: vec3<f32>) -> @builtin(position) vec4<f32> {
    var clip = light.light_view_projection * (draw.model * vec4(position, 1.0));
    if (CLAMP_SHADOW_DEPTH) {
        clip.z = clamp(clip.z, 0.0, clip.w);
    }
    return clip;
}

/// How much of the sun reaches `world_pos`: 1 = fully lit, 0 = fully shadowed.
/// Tent-weighted 4x4 PCF with a receiver-plane bias; see `shadow_visibility`
/// in rasterization.metal for the reasoning.
fn shadow_visibility(world_pos: vec3<f32>, view_depth: f32) -> f32 {
    let light_clip = light.light_view_projection * vec4(world_pos, 1.0);
    let ndc = light_clip.xyz / light_clip.w;
    // Shadow-map (u, v, depth). NDC +Y is up; texture v runs down.
    let q = vec3(ndc.x * 0.5 + 0.5, 0.5 - ndc.y * 0.5, ndc.z);

    // Derivatives first, in uniform control flow.
    let qdx = dpdx(q);
    let qdy = dpdy(q);

    if (light.shadow_strength <= 0.0) {
        return 1.0;
    }
    if (any(q.xy < vec2(0.0)) || any(q.xy > vec2(1.0)) || q.z > 1.0 || q.z < 0.0) {
        return 1.0;
    }

    let size = f32(textureDimensions(shadow_map).x);
    let n = cross(qdx, qdy);
    let n_len = length(n);
    var depth_per_uv = vec2(0.0);
    if (n_len > 0.0) {
        let nz = select(min(n.z, -1e-6 * n_len), max(n.z, 1e-6 * n_len), n.z >= 0.0);
        depth_per_uv = -n.xy / nz;
    }
    let cap_per_uv = light.shadow_receiver_slope_cap * size;
    depth_per_uv = clamp(depth_per_uv, vec2(-cap_per_uv), vec2(cap_per_uv));
    let reference = q.z - light.shadow_depth_bias;

    // Texel-centre space: texel k's centre sits at k + 0.5 texels.
    let pos = q.xy * size - 0.5;
    let base = floor(pos);
    let f = pos - base;
    var wx = array<f32, 4>(1.0 - f.x, 1.0, 1.0, f.x);
    var wy = array<f32, 4>(1.0 - f.y, 1.0, 1.0, f.y);
    let max_index = i32(size) - 1;

    var lit = 0.0;
    for (var j = 0; j < 4; j++) {
        for (var i = 0; i < 4; i++) {
            let texel_index = base + vec2(f32(i - 1), f32(j - 1));
            let centre_uv = (texel_index + 0.5) / size;
            let receiver = reference + dot(depth_per_uv, centre_uv - q.xy);
            let coord = clamp(vec2<i32>(texel_index), vec2(0), vec2(max_index));
            let occluder = textureLoad(shadow_map, coord, 0);
            lit += wx[i] * wy[j] * select(0.0, 1.0, receiver <= occluder);
        }
    }
    lit *= 1.0 / 9.0;

    let fade_start = light.shadow_distance * (1.0 - SHADOW_FADE_FRACTION);
    lit = mix(lit, 1.0, smoothstep(fade_start, light.shadow_distance, view_depth));

    return mix(1.0, lit, light.shadow_strength);
}

// ============================================================================
// Point and spot lights (clustered)
// ============================================================================

/// The cluster a fragment at `pixel` (origin top-left) and `view_depth` is in;
/// `cluster_of` in `lights.rs` is its CPU twin.
fn cluster_index(pixel: vec2<f32>, view_depth: f32) -> u32 {
    let tx = min(u32(max(pixel.x * cluster_info.tile_and_slice.x, 0.0)), CLUSTER_TILES_X - 1u);
    let ty = min(u32(max(pixel.y * cluster_info.tile_and_slice.y, 0.0)), CLUSTER_TILES_Y - 1u);
    let s = log2(max(view_depth, 1e-4)) * cluster_info.tile_and_slice.z
        + cluster_info.tile_and_slice.w;
    let tz = u32(clamp(s, 0.0, f32(CLUSTER_SLICES - 1u)));
    return (tz * CLUSTER_TILES_Y + ty) * CLUSTER_TILES_X + tx;
}

/// The `i`th 16-bit light index: the low half of word `i / 2` for even `i`,
/// the high half for odd (the indices are uploaded little-endian).
fn light_index(i: u32) -> u32 {
    return (light_indices[i >> 1u] >> ((i & 1u) * 16u)) & 0xffffu;
}

/// Light from this fragment's cluster's point and spot lights, in linear space,
/// already multiplied by `albedo`.
fn local_lights(
    albedo: vec3<f32>,
    normal: vec3<f32>,
    world_pos: vec3<f32>,
    view_dir: vec3<f32>,
    pixel: vec2<f32>,
    view_depth: f32,
) -> vec3<f32> {
    var sum = vec3(0.0);
    if (cluster_info.counts.x == 0u) {
        return sum;
    }
    let run = clusters[cluster_index(pixel, view_depth)];
    for (var i = 0u; i < run.y; i++) {
        let l = lights[light_index(run.x + i)];
        let to_light = l.position_inv_range_sq.xyz - world_pos;
        let d2 = dot(to_light, to_light);
        let ratio2 = d2 * l.position_inv_range_sq.w;
        if (ratio2 >= 1.0) {
            continue;
        }
        let window = 1.0 - ratio2 * ratio2;
        var attenuation = window * window / max(d2, LIGHT_MIN_DISTANCE_SQ);
        let to_light_dir = to_light * inverseSqrt(max(d2, 1e-12));
        if (l.spot_params.y > 0.5) {
            attenuation *= smoothstep(
                l.spot_direction.w,
                l.spot_params.x,
                dot(-to_light_dir, l.spot_direction.xyz),
            );
        }
        let diff = max(dot(normal, to_light_dir), 0.0);
        let half_dir = normalize(to_light_dir + view_dir);
        let spec = pow(max(dot(normal, half_dir), 0.0), light.shininess) * step(1e-4, diff);
        sum += (diff + light.specular_intensity * spec) * attenuation * l.radiance.xyz;
    }
    return sum * albedo;
}

// ============================================================================
// Lighting
// ============================================================================

/// What a clear coat mirrors along `dir`: the gradient sky above the horizon,
/// graded as the sky pass grades it, and a dim ground below.
fn coat_environment(dir: vec3<f32>) -> vec3<f32> {
    let t = 1.0 - exp(-max(dir.y, 0.0) / SKY_HORIZON_BAND);
    let sky = mix(light.sky_horizon_color, light.sky_top_color, t);
    let ground = light.sky_horizon_color * COAT_GROUND;
    return mix(ground, sky, smoothstep(-COAT_HORIZON_BLEND, COAT_HORIZON_BLEND, dir.y));
}

/// Blinn-Phong lit colour in linear space: the sun (its direct light scaled by
/// `shadow`), the cluster's lights, emission, clear coat, then fog. `emissive`
/// is the draw's emission (xyz) and clear coat (w).
fn lit_linear(
    albedo: vec3<f32>,
    emissive: vec4<f32>,
    world_normal: vec3<f32>,
    world_pos: vec3<f32>,
    view_depth: f32,
    pixel: vec2<f32>,
    shadow: f32,
) -> vec3<f32> {
    let normal = normalize(world_normal);
    let light_dir = normalize(-light.direction);

    let ambient = light.ambient_intensity * light.color;
    let diff = max(dot(normal, light_dir), 0.0);
    let diffuse = light.diffuse_intensity * diff * light.color;

    let view_dir = normalize(light.camera_position - world_pos);
    let half_dir = normalize(light_dir + view_dir);
    var spec = pow(max(dot(normal, half_dir), 0.0), light.shininess);
    spec *= step(1e-4, diff);
    let specular = light.specular_intensity * light.diffuse_intensity * spec * light.color;

    var lit = (ambient + (diffuse + specular) * shadow) * albedo;
    lit += local_lights(albedo, normal, world_pos, view_dir, pixel, view_depth) + emissive.xyz;

    let coat = emissive.w;
    if (coat > 0.0) {
        let facing = clamp(dot(normal, view_dir), 0.0, 1.0);
        let fresnel = COAT_F0 + (1.0 - COAT_F0) * pow(1.0 - facing, 5.0);
        let mirrored = coat_environment(reflect(-view_dir, normal));
        let glint = pow(max(dot(normal, half_dir), 0.0), COAT_SHININESS) * step(1e-4, diff);
        lit += coat * (fresnel * mirrored
            + COAT_GLINT * glint * shadow * light.diffuse_intensity * light.color);
    }
    return apply_fog(lit, view_depth, world_pos.y);
}

// ============================================================================
// Vertex-colour pipeline
// ============================================================================

struct VertexIn {
    @location(0) position: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) color: vec3<f32>,
};

struct VertexOut {
    @builtin(position) position: vec4<f32>,
    @location(0) world_normal: vec3<f32>,
    @location(1) world_position: vec3<f32>,
    @location(2) color: vec3<f32>,
    /// Positive view-space distance, for fog, shadow fade and clusters.
    @location(3) view_depth: f32,
    @location(4) @interpolate(flat) emissive: vec4<f32>,
};

@vertex
fn vertex_main(vertex: VertexIn) -> VertexOut {
    var output: VertexOut;
    let clip = draw.model_view_projection * vec4(vertex.position, 1.0);
    output.position = clip;
    output.world_position = (draw.model * vec4(vertex.position, 1.0)).xyz;
    output.world_normal = (draw.normal_matrix * vec4(vertex.normal, 0.0)).xyz;
    output.color = vertex.color;
    // Clip w is the positive view-space depth for a right-handed projection.
    output.view_depth = clip.w;
    output.emissive = draw.emissive;
    return output;
}

@fragment
fn fragment_main(fragment: VertexOut) -> @location(0) vec4<f32> {
    let shadow = shadow_visibility(fragment.world_position, fragment.view_depth);
    let lit = lit_linear(
        fragment.color,
        fragment.emissive,
        fragment.world_normal,
        fragment.world_position,
        fragment.view_depth,
        fragment.position.xy,
        shadow,
    );
    return vec4(present_color(lit), 1.0);
}

// ============================================================================
// Textured pipeline
// ============================================================================

struct TexturedVertexIn {
    @location(0) position: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) uv: vec2<f32>,
};

struct TexturedVertexOut {
    @builtin(position) position: vec4<f32>,
    @location(0) world_normal: vec3<f32>,
    @location(1) world_position: vec3<f32>,
    @location(2) uv: vec2<f32>,
    @location(3) view_depth: f32,
    @location(4) @interpolate(flat) emissive: vec4<f32>,
};

@vertex
fn textured_vertex_main(vertex: TexturedVertexIn) -> TexturedVertexOut {
    var output: TexturedVertexOut;
    let clip = draw.model_view_projection * vec4(vertex.position, 1.0);
    output.position = clip;
    output.world_position = (draw.model * vec4(vertex.position, 1.0)).xyz;
    output.world_normal = (draw.normal_matrix * vec4(vertex.normal, 0.0)).xyz;
    output.uv = vertex.uv;
    output.view_depth = clip.w;
    output.emissive = draw.emissive;
    return output;
}

@fragment
fn textured_fragment_main(fragment: TexturedVertexOut) -> @location(0) vec4<f32> {
    let sampled = textureSample(base_color, base_color_sampler, fragment.uv);
    let albedo = sampled.rgb * draw.base_color_factor.rgb;
    let shadow = shadow_visibility(fragment.world_position, fragment.view_depth);
    let lit = lit_linear(
        albedo,
        fragment.emissive,
        fragment.world_normal,
        fragment.world_position,
        fragment.view_depth,
        fragment.position.xy,
        shadow,
    );
    return vec4(present_color(lit), sampled.a * draw.base_color_factor.a);
}

// ============================================================================
// Gradient sky, sun, rainbow and lightning
// ============================================================================

struct SkyOut {
    @builtin(position) position: vec4<f32>,
    /// -1..1 clip position, unprojected to the view ray.
    @location(0) ndc: vec2<f32>,
};

const RAINBOW_RADIUS: f32 = 42.0;
const RAINBOW_WIDTH: f32 = 2.2;
const RAINBOW_SECONDARY_RADIUS: f32 = 51.0;
const RAINBOW_SECONDARY_WIDTH: f32 = 3.2;
const RAINBOW_SECONDARY_GAIN: f32 = 0.35;
const RAINBOW_COVER: f32 = 0.45;
const RAINBOW_MIN_SKY: f32 = 0.12;
const RAINBOW_INSIDE: f32 = 0.12;
const RAINBOW_INSIDE_FADE: f32 = 10.0;
const RAINBOW_HORIZON_FADE: f32 = 0.015;

/// Rec. 709 luminance weights.
const LUMA: vec3<f32> = vec3(0.2126, 0.7152, 0.0722);

/// The colour `u` of the way across a bow's band, violet (0) to red (1).
fn rainbow_hue(u: f32) -> vec3<f32> {
    var hues = array<vec3<f32>, 6>(
        vec3(0.40, 0.00, 0.85),
        vec3(0.00, 0.25, 1.00),
        vec3(0.00, 0.85, 0.25),
        vec3(1.00, 0.90, 0.00),
        vec3(1.00, 0.40, 0.00),
        vec3(0.90, 0.00, 0.00),
    );
    let x = clamp(u, 0.0, 1.0) * 5.0;
    let i = min(i32(x), 4);
    return mix(hues[i], hues[i + 1], x - f32(i));
}

/// How much of a bow's band is at `u` across it.
fn rainbow_band(u: f32) -> f32 {
    return smoothstep(-0.2, 0.15, u) * (1.0 - smoothstep(0.85, 1.2, u));
}

/// A bow's colour `u` across its band, saturated, as bright as `brightness`.
fn rainbow_colour(u: f32, brightness: f32) -> vec3<f32> {
    let hue = rainbow_hue(u);
    return hue / max(dot(hue, LUMA), 0.15) * brightness;
}

/// `sky` along `ray_dir` with the rainbow laid over it.
fn rainbow_sky(ray_dir: vec3<f32>, sky: vec3<f32>) -> vec3<f32> {
    let angle = acos(clamp(dot(ray_dir, fx.rainbow.xyz), -1.0, 1.0)) * (180.0 / PI);
    let brightness = max(dot(sky, LUMA), RAINBOW_MIN_SKY);
    let cover = RAINBOW_COVER * fx.rainbow.w * smoothstep(0.0, RAINBOW_HORIZON_FADE, ray_dir.y);
    let inner = RAINBOW_RADIUS - RAINBOW_WIDTH;
    let inside = smoothstep(inner - RAINBOW_INSIDE_FADE, inner, angle)
        * (1.0 - smoothstep(inner, inner + 0.5, angle));
    var colour = sky * (1.0 + inside * RAINBOW_INSIDE * cover / RAINBOW_COVER);
    let u1 = (angle - inner) / RAINBOW_WIDTH;
    colour = mix(colour, rainbow_colour(u1, brightness), rainbow_band(u1) * cover);
    let u2 = (angle - RAINBOW_SECONDARY_RADIUS) / RAINBOW_SECONDARY_WIDTH;
    colour = mix(
        colour,
        rainbow_colour(1.0 - u2, brightness),
        rainbow_band(u2) * RAINBOW_SECONDARY_GAIN * cover,
    );
    return colour;
}

const BOLT_STROKES: i32 = 14;
const BOLT_LEAN: f32 = 0.85;
const BOLT_CORE: f32 = 0.0035;
const BOLT_GLOW: f32 = 0.016;
const BOLT_GLOW_GAIN: f32 = 0.22;
const BOLT_CLOUD: f32 = 0.12;
const BOLT_CLOUD_GAIN: f32 = 0.05;
const BOLT_TOP_FADE: f32 = 0.18;
const BOLT_BRANCH_LENGTH: f32 = 0.32;
const BOLT_BRANCH_GAIN: f32 = 0.55;
const BOLT_BRANCH_DRIFT: f32 = 0.55;

/// A repeatable pseudo-random number in 0..1 for stroke `k` of a bolt.
fn bolt_hash(seed: f32, salt: f32, k: f32) -> f32 {
    return fract(sin(seed * 12.9898 + salt * 4.1414 + k * 78.233) * 43758.5453);
}

/// Where a bolt's path is across, in units of its height, `t` of the way up.
fn bolt_path(t: f32, seed: f32, salt: f32, drift: f32) -> f32 {
    let down = (1.0 - clamp(t, 0.0, 1.0)) * f32(BOLT_STROKES);
    let stroke = min(i32(down), BOLT_STROKES - 1);
    var x = 0.0;
    for (var k = 0; k < stroke; k++) {
        x += ((bolt_hash(seed, salt, f32(k)) - 0.5) * 2.0 * BOLT_LEAN + drift)
            / f32(BOLT_STROKES);
    }
    let lean = (bolt_hash(seed, salt, f32(stroke)) - 0.5) * 2.0 * BOLT_LEAN + drift;
    return x + lean * (down - f32(stroke)) / f32(BOLT_STROKES);
}

/// How lit a pixel `d` radians across from a channel is.
fn bolt_channel(d: f32) -> f32 {
    return (1.0 - smoothstep(BOLT_CORE * 0.5, BOLT_CORE, d)) + exp(-d / BOLT_GLOW) * BOLT_GLOW_GAIN;
}

/// The light a bolt of lightning adds to the sky along `ray_dir`.
fn bolt_light(ray_dir: vec3<f32>) -> vec3<f32> {
    let toward = fx.bolt.xyz;
    let along = dot(ray_dir, toward);
    if (along <= 0.0) {
        return vec3(0.0);
    }
    let height = fx.bolt.w;
    let elevation = asin(clamp(ray_dir.y, -1.0, 1.0));
    let t = elevation / height;
    let right = vec3(-toward.z, 0.0, toward.x);
    let across = atan2(dot(ray_dir, right), along) * cos(elevation);
    let seed = fx.bolt_light.w;

    var glow = 0.0;
    var cloud = 0.0;
    if (t > -0.02 && t < 1.0) {
        let x = bolt_path(t, seed, 0.0, 0.0) * height;
        let top = 1.0 - smoothstep(1.0 - BOLT_TOP_FADE, 1.0, t);
        glow += bolt_channel(abs(across - x)) * top;
        cloud = exp(-abs(across - x) / BOLT_CLOUD) * top;
        let branch_from = 0.45 + 0.3 * bolt_hash(seed, 7.0, 0.0);
        let side = select(1.0, -1.0, bolt_hash(seed, 7.0, 1.0) < 0.5);
        if (t < branch_from && t > branch_from - BOLT_BRANCH_LENGTH) {
            let start = bolt_path(branch_from, seed, 0.0, 0.0);
            let run = bolt_path(1.0 - (branch_from - t), seed, 13.0, side * BOLT_BRANCH_DRIFT);
            let xb = (start + run) * height;
            let fade = (t - (branch_from - BOLT_BRANCH_LENGTH)) / BOLT_BRANCH_LENGTH;
            glow += bolt_channel(abs(across - xb)) * BOLT_BRANCH_GAIN * fade;
        }
    }
    return fx.bolt_light.rgb * (glow + cloud * BOLT_CLOUD_GAIN);
}

/// A fullscreen triangle (no vertex buffer) at the far plane.
@vertex
fn sky_vertex_main(@builtin(vertex_index) index: u32) -> SkyOut {
    var corners = array<vec2<f32>, 3>(vec2(-1.0, -3.0), vec2(-1.0, 1.0), vec2(3.0, 1.0));
    var output: SkyOut;
    output.position = vec4(corners[index], 1.0, 1.0);
    output.ndc = corners[index];
    return output;
}

/// The world-space view ray through a fullscreen-pass pixel, from its NDC.
fn sky_view_ray(ndc: vec2<f32>) -> vec3<f32> {
    let near_h = light.inverse_view_projection * vec4(ndc, 0.0, 1.0);
    let far_h = light.inverse_view_projection * vec4(ndc, 1.0, 1.0);
    return normalize(far_h.xyz / far_h.w - near_h.xyz / near_h.w);
}

/// The gradient sky graded by elevation, the sun disc and glow, and the
/// atmosphere's rainbow and bolt, tonemapped like the rest of the scene.
@fragment
fn sky_fragment_main(fragment: SkyOut) -> @location(0) vec4<f32> {
    let ray_dir = sky_view_ray(fragment.ndc);

    let t = 1.0 - exp(-max(ray_dir.y, 0.0) / SKY_HORIZON_BAND);
    var sky = mix(light.sky_horizon_color, light.sky_top_color, t);

    let cos_to_sun = dot(ray_dir, normalize(-light.direction));
    let disc = smoothstep(SUN_DISC_COS_OUTER, SUN_DISC_COS_INNER, cos_to_sun);
    var glow = smoothstep(SUN_GLOW_COS, 1.0, cos_to_sun);
    glow = glow * glow * glow;
    let sun = light.color * light.diffuse_intensity * (disc * SUN_DISC_GAIN + glow * SUN_GLOW_GAIN);

    if (fx.rainbow.w > 0.0) {
        sky = rainbow_sky(ray_dir, sky);
    }
    var extra = vec3(0.0);
    if (fx.bolt_light.r + fx.bolt_light.g + fx.bolt_light.b > 0.0) {
        extra += bolt_light(ray_dir);
    }

    return vec4(present_color(sky + sun + extra), 1.0);
}
