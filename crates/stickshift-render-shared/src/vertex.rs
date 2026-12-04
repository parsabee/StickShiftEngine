// Copyright (c) 2026 Parsa Bagheri
//
// This software is released under the Apache-2.0 License.

//! GPU-facing vertex and uniform layouts for the raster backend.
//!
//! These `#[repr(C)]` structs mirror the layouts declared in
//! `shaders/rasterization.metal`. Their byte layout is load-bearing: it must
//! match the Metal side exactly, so the sizes — and, for [`LightUniforms`], the
//! offset of every alignment-sensitive field — are asserted by tests.

use stickshift_math::glam::{Mat3, Mat4, Vec3};
use stickshift_render_api::{Atmosphere, SunSky};

use crate::shadow::ShadowFit;

/// One interleaved vertex: position, normal, and per-vertex color.
///
/// Matches `VertexIn` in `rasterization.metal` — three `float3`s, 36 bytes,
/// with attributes at offsets 0 / 12 / 24.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Vertex {
    /// Model-space position.
    pub position: [f32; 3],
    /// Surface normal.
    pub normal: [f32; 3],
    /// Per-vertex RGB color in `0.0..=1.0`.
    pub color: [f32; 3],
}

/// Per-draw uniform: the model-view-projection, model and normal matrices, and
/// the draw's emissive colour.
///
/// Matches `Uniforms` in `rasterization.metal` — three `float4x4`s and a
/// `float4`, 208 bytes.
///
/// # Layout contract
///
/// This `#[repr(C)]` struct is written verbatim into a GPU `MTLBuffer` and read
/// back by `rasterization.metal`'s `Uniforms` at `[[buffer(1)]]`. The two sides
/// must stay in lockstep:
///
/// - Rust `model_view_projection: [[f32; 4]; 4]` (column-major) ⇔ MSL
///   `float4x4 modelViewProjection`.
/// - Rust `model: [[f32; 4]; 4]` ⇔ MSL `float4x4 model`. The **model matrix**
///   is needed by the look stack: fog and shadow-map lookups are
///   computed in world space, so the vertex shaders must reconstruct the world
///   position and normal from the un-projected model transform. The depth-only
///   shadow caster pass also reads it, combining it with the light's
///   view-projection instead of the camera's.
/// - Rust `normal_matrix: [[f32; 4]; 4]` ⇔ MSL `float4x4 normalMatrix`: what the
///   lit vertex shaders transform normals by (see [`normal_matrix`]).
/// - Rust `emissive: [f32; 4]` ⇔ MSL `float4 emissive`: the draw's
///   [`MaterialParams::emissive`](stickshift_render_api::MaterialParams::emissive)
///   in `xyz`, added by both lit pipelines. It rides in this per-draw slot, which
///   has room for it, so an emissive draw costs no extra ring slot or binding.
/// - Size is **exactly 208 bytes** (asserted by `uniforms_is_208_bytes`).
/// - When sub-allocated from the uniform ring the struct is written at a
///   [`UNIFORM_RING_STRIDE`]-byte-aligned offset so it satisfies the Apple GPU
///   256-byte `set_vertex_buffer` offset requirement; the struct itself only
///   needs its natural 16-byte alignment, the stride padding lives in the ring.
///
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct Uniforms {
    /// Combined model-view-projection matrix, column-major.
    pub model_view_projection: [[f32; 4]; 4],
    /// Model (world) matrix, column-major — drives world-space fog + shadow lookups,
    /// and places casters in the shadow pass.
    pub model: [[f32; 4]; 4],
    /// Normal matrix, column-major: [`normal_matrix`] of `model`. The shaders
    /// multiply `float4(normal, 0)` by it and normalise.
    pub normal_matrix: [[f32; 4]; 4],
    /// Linear RGB emissive colour in `xyz`, added to the lit surface before
    /// fog, and the draw's clear coat
    /// ([`MaterialParams::clearcoat`](stickshift_render_api::MaterialParams::clearcoat))
    /// in `w`.
    pub emissive: [f32; 4],
}

/// The matrix that carries normals through `model`.
///
/// Normals transform by the inverse-transpose of the model's upper 3×3, not by
/// the model itself: under non-uniform scale `model * n` tilts a normal away
/// from its surface (squash a sphere and its highlights slide), while the
/// inverse-transpose keeps it perpendicular.
///
/// When the 3×3 is a rotation times a **uniform** scale, the inverse-transpose
/// is the 3×3 itself up to a positive factor, which the shaders' normalisation
/// removes. Then `model` is returned unchanged, so those draws (all of the
/// pixel-hash scenes) shade bit-for-bit as before. A singular 3×3 (a zero
/// scale) has no inverse and also falls back to `model`.
#[must_use]
pub fn normal_matrix(model: Mat4) -> Mat4 {
    let m = Mat3::from_mat4(model);
    let gram = m.transpose() * m;
    let scale = gram.x_axis.x;
    let tolerance = 1e-5 * scale.abs().max(f32::MIN_POSITIVE);
    let conformal = [
        gram.y_axis.y - scale,
        gram.z_axis.z - scale,
        gram.x_axis.y,
        gram.x_axis.z,
        gram.y_axis.z,
    ]
    .iter()
    .all(|d| d.abs() <= tolerance);
    let det = m.determinant();
    if conformal || det.abs() <= f32::EPSILON * scale.abs().powf(1.5) || !det.is_finite() {
        return model;
    }
    Mat4::from_mat3(m.inverse().transpose())
}

/// Per-slot byte stride of the uniform ring.
///
/// Apple GPUs require the `offset` passed to `setVertexBuffer:offset:atIndex:`
/// to be a multiple of 256 bytes. A [`Uniforms`] is only 208 bytes, so each ring
/// slot is padded up to this stride and every per-draw offset is a multiple of
/// it — see the uniform-ring docs in `stickshift-render`'s `backend`. Kept next to [`Uniforms`] so
/// the layout contract and its GPU alignment requirement live together.
pub const UNIFORM_RING_STRIDE: u64 = 256;

/// Per-draw material parameters for the **textured** pipeline.
///
/// Matches `MaterialUniforms` in `rasterization.metal` — a single `float4`
/// base-color factor, **16 bytes**. Written into the uniform ring alongside the
/// per-draw MVP and bound at fragment `[[buffer(2)]]` so the textured fragment
/// shader multiplies the sampled base-color texture by the material factor.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct MaterialUniforms {
    /// Linear RGBA base-color factor, multiplied with the sampled texture.
    pub base_color_factor: [f32; 4],
}

impl Default for MaterialUniforms {
    fn default() -> Self {
        Self {
            base_color_factor: [1.0, 1.0, 1.0, 1.0],
        }
    }
}

/// The frame's shared uniforms: the directional sun + Phong parameters, the
/// look parameters (gradient sky, distance fog), the shadow-map
/// parameters, the camera block, and the light view-projection. One
/// of these is uploaded per frame and bound at fragment `[[buffer(0)]]` for
/// **every** pass that shades (sky, untextured, textured), and at vertex
/// `[[buffer(2)]]` for the depth-only shadow caster pass.
///
/// Matches `Light` in `rasterization.metal`. Laid out to Metal's `constant`
/// buffer alignment rules — every `float3` is 16-byte aligned/sized — for a
/// total of **256 bytes** (asserted by `light_uniforms_is_256_bytes` and at
/// compile time, with the
/// offset of every `float3`/`float4x4` field asserted alongside it). The explicit
/// `_pad*` fields reproduce the padding the MSL compiler inserts, so the Rust
/// bytes land on the exact offsets the shader reads.
///
/// # Layout contract
///
/// A Rust↔MSL padding mismatch here once silently disabled the entire look stack
/// and was only noticed when a pixel hash was re-blessed (see the re-bless note on
/// `REFERENCE_HASH` in `tests/pixel_hash.rs`). The failure is silent because the
/// shader still reads *something* at every offset. Two rules keep it from
/// recurring:
///
/// 1. Every field's byte offset is commented below **and** asserted by
///    `light_uniforms_field_offsets` for the alignment-sensitive ones, so a
///    reordering that shifts a `float3` fails a test instead of changing the look.
/// 2. The struct is written into a 256-byte uniform-ring slot
///    ([`UNIFORM_RING_STRIDE`]), so it may keep growing — but the size assertion
///    must be updated deliberately, never widened to a range.
///
/// # Camera block
///
/// `camera_position` and `inverse_view_projection` are the frame's *camera*, not
/// its light. They live in this
/// struct because it is the one fragment buffer bound to every shading pass, and
/// both consumers are lighting: `lit_linear` needs
/// [`camera_position`](Self::camera_position) for view-dependent specular, and the
/// sky pass needs [`inverse_view_projection`](Self::inverse_view_projection) to
/// turn a fullscreen-pass NDC into a world-space view ray so it can find the sun.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct LightUniforms {
    /// Light direction in world space (points *from* the light). Offset 0.
    pub direction: [f32; 3],
    /// Alignment padding.
    pub _padding1: f32,
    /// Light RGB color. Offset 16.
    pub color: [f32; 3],
    /// Alignment padding.
    pub _padding2: f32,
    /// Constant ambient strength. Offset 32.
    pub ambient_intensity: f32,
    /// Diffuse (Lambertian) strength: the sun's intensity.
    pub diffuse_intensity: f32,
    /// Specular highlight strength, relative to the light: the sun's highlights
    /// are this times its intensity ([`diffuse_intensity`](Self::diffuse_intensity)),
    /// so a dimmer sun has dimmer highlights and a sun at zero has none.
    pub specular_intensity: f32,
    /// Phong specular exponent.
    pub shininess: f32,

    /// Linear zenith color of the gradient sky. Offset 48.
    pub sky_top_color: [f32; 3],
    /// Alignment padding.
    pub _padding3: f32,
    /// Linear horizon color; distance fog blends toward this. Offset 64.
    pub sky_horizon_color: [f32; 3],
    /// Padding: an MSL `float3` occupies 16 bytes, so `fog_density` must land at
    /// offset 80 (not 76) to match the shader's `Light` struct.
    pub _padding_horizon: f32,
    /// Exponential fog density (0 disables fog). Offset 80.
    pub fog_density: f32,
    /// View distance at which fog begins. Offset 84.
    pub fog_start: f32,
    /// World `Y` at or below which the distance fog is at **full** strength.
    /// Above it the fog thins out over [`fog_falloff`](Self::fog_falloff), so the
    /// fog hugs the ground/horizon (hiding the streaming spawn edge) without
    /// washing out tall geometry like the skyline backdrop. Offset 88.
    pub fog_height: f32,
    /// How fast the fog thins above [`fog_height`](Self::fog_height), in world
    /// units (an e-fold). `0` disables the height falloff (fog is uniform with
    /// height, the original behaviour). Offset 92.
    pub fog_falloff: f32,
    /// Constant shadow-map depth bias, in **map depth units** (`0..1`), subtracted
    /// from every receiver's lookup depth. Set per frame by
    /// [`apply_shadow_fit`](Self::apply_shadow_fit) from the world-unit
    /// [`SHADOW_DEPTH_BIAS_WORLD`](crate::shadow::SHADOW_DEPTH_BIAS_WORLD), divided by
    /// the fit's depth range. Offset 96.
    pub shadow_depth_bias: f32,
    /// Cap on the receiver-plane depth gradient per map texel, in map depth units;
    /// from [`SHADOW_RECEIVER_SLOPE_CAP_WORLD`](crate::shadow::SHADOW_RECEIVER_SLOPE_CAP_WORLD).
    /// Offset 100.
    pub shadow_receiver_slope_cap: f32,
    /// View depth the shadow map covers; shadows fade out over the last
    /// [`SHADOW_FADE_FRACTION`](crate::shadow::SHADOW_FADE_FRACTION) of it. Offset 104.
    pub shadow_distance: f32,
    /// How dark a fully shadowed fragment is, `0..=1`: `1` removes all of
    /// the sun's direct light (only sky fill remains), `0` disables shadowing.
    /// Offset 108.
    pub shadow_strength: f32,

    /// Camera position in world space, so specular is view-dependent
    /// instead of using a constant view vector. Offset 112.
    pub camera_position: [f32; 3],
    /// Padding: `camera_position` is an MSL `float3` (16 bytes), so the matrix
    /// below must land at offset 128.
    pub _padding_camera: f32,
    /// Inverse of the frame's view-projection, column-major. The sky is a
    /// fullscreen pass with no geometry, so it unprojects its NDC through this to
    /// recover the world-space view ray it needs to find the sun. Offset 128.
    pub inverse_view_projection: [[f32; 4]; 4],
    /// World → shadow-map clip space for the sun, column-major: the
    /// fitted orthographic projection times the light view. The depth-only caster
    /// pass renders with it, and the lit shaders look receivers up with it.
    /// Offset 192.
    pub light_view_projection: [[f32; 4]; 4],
}

impl LightUniforms {
    /// Overwrite the sun + sky fields from the engine-generic seam description,
    /// leaving everything else (specular response, fog, shadow-map
    /// parameters, camera) untouched.
    ///
    /// This is the **only** place a [`SunSky`] becomes GPU bytes, and the light
    /// direction is taken from [`SunSky::direction`] rather than rebuilt here — so
    /// the vector the geometry shades with and the vector the sky draws its sun disc
    /// at are the same number, by construction.
    pub fn apply_sun_sky(&mut self, sun: &SunSky) {
        self.direction = sun.direction().to_array();
        self.color = sun.sun_color;
        // The seam's "sky fill" *is* the Phong ambient term, and its "sun intensity"
        // the diffuse one; the mapping lives here so the seam can keep talking about
        // a sky instead of a lighting model.
        self.ambient_intensity = sun.sky_fill;
        self.diffuse_intensity = sun.sun_intensity;
        self.sky_top_color = sun.sky_zenith_color;
        self.sky_horizon_color = sun.sky_horizon_color;
    }

    /// Fold the frame's camera into the uniforms: its world position (for
    /// view-dependent specular) and the inverse of its view-projection (for the sky
    /// pass's view ray).
    ///
    /// Takes the matrix the caller already pushed through the seam rather than
    /// deriving the position from it — the position arrives across the seam too, so
    /// no inverse is trusted with it.
    pub fn apply_camera(&mut self, position: Vec3, view_projection: Mat4) {
        self.camera_position = position.to_array();
        self.inverse_view_projection = view_projection.inverse().to_cols_array_2d();
    }

    /// Fold this frame's fitted shadow projection into the uniforms: the
    /// light view-projection, and the world-unit bias constants converted into map
    /// depth units for this fit's depth range.
    ///
    /// The fit is computed from [`direction`](Self::direction) — the seam-driven sun —
    /// so there is no second light direction anywhere; see
    /// [`fit_shadow_frustum`](crate::shadow::fit_shadow_frustum).
    pub fn apply_shadow_fit(&mut self, fit: &ShadowFit) {
        use crate::shadow::{SHADOW_DEPTH_BIAS_WORLD, SHADOW_RECEIVER_SLOPE_CAP_WORLD};
        let range = fit.depth_range.max(f32::EPSILON);
        self.light_view_projection = fit.light_view_projection.to_cols_array_2d();
        self.shadow_depth_bias = SHADOW_DEPTH_BIAS_WORLD / range;
        self.shadow_receiver_slope_cap = SHADOW_RECEIVER_SLOPE_CAP_WORLD / range;
        self.shadow_distance = fit.shadow_distance;
    }
}

// The layout contract, enforced at compile time as well as by the tests below: a
// size change that is not mirrored in `rasterization.metal` must not build. 256
// is also exactly one light-ring slot (`UNIFORM_RING_STRIDE`).
const _: () = assert!(std::mem::size_of::<LightUniforms>() == 256);
const _: () = assert!(std::mem::offset_of!(LightUniforms, camera_position) == 112);
const _: () = assert!(std::mem::offset_of!(LightUniforms, inverse_view_projection) == 128);
const _: () = assert!(std::mem::offset_of!(LightUniforms, light_view_projection) == 192);

impl Default for LightUniforms {
    fn default() -> Self {
        // The sun/sky half of the defaults comes from the seam's own
        // `SunSky::default()` so there is exactly one default sun in the engine; the
        // rest (specular response, fog, shadow strength) are backend look defaults with
        // no seam representation yet.
        let sun = SunSky::default();
        Self {
            // Derived from the angles, never hand-written: see `apply_sun_sky`.
            direction: sun.direction().to_array(),
            _padding1: 0.0,
            color: sun.sun_color,
            _padding2: 0.0,
            ambient_intensity: sun.sky_fill,
            diffuse_intensity: sun.sun_intensity,
            specular_intensity: 0.5,
            shininess: 32.0,
            // Look defaults: a calm blue gradient sky and **deep horizon fog**: the scene stays completely clear
            // out to `fog_start`, then the density ramps hard so everything near the
            // streaming spawn edge is fully blended into the horizon — which hides
            // content popping in at the spawn distance while leaving the mid-ground
            // (and the skyline backdrop) crisp.
            //
            // Tuned to the playable demo's reach, which is the only content that
            // draws this far out: it streams 180 units ahead of the car, so the
            // fog clears to 105 and is ~98% opaque at 105 + 2·30 = 165 view depth
            // (3× the original 35 / 0.10 pair, which served a 60-unit reach — the
            // look at a given *fraction* of the reach is unchanged). These live
            // here rather than in the game because the render seam has no fog
            // parameters yet; a scene that fits within 105 units sees no fog at
            // all, which is why the pixel-hash reference scenes are unaffected.
            sky_top_color: sun.sky_zenith_color,
            _padding3: 0.0,
            sky_horizon_color: sun.sky_horizon_color,
            _padding_horizon: 0.0,
            fog_density: 1.0 / 30.0,
            fog_start: 105.0,
            // Fog hugs the ground: full strength at/below the roadway, thinning
            // upward so the skyline backdrop and tall buildings stay readable.
            // Deliberately *not* scaled with the distances above: it is a world
            // height (the road deck sits at y = -0.3), not a view distance.
            fog_height: 2.0,
            fog_falloff: 5.0,
            // Shadow map: the bias and distance terms are refitted every
            // frame by `apply_shadow_fit`; until the first fit, the defaults the
            // default camera would get. A shadowed fragment keeps only sky fill.
            shadow_depth_bias: 0.0,
            shadow_receiver_slope_cap: 0.0,
            shadow_distance: crate::shadow::shadow_distance_for_fog(105.0, 1.0 / 30.0),
            shadow_strength: 1.0,
            // No camera pushed yet: the origin and an identity view-projection (whose
            // inverse is the identity), matching the backend's own default camera.
            camera_position: [0.0, 0.0, 0.0],
            _padding_camera: 0.0,
            inverse_view_projection: Mat4::IDENTITY.to_cols_array_2d(),
            light_view_projection: Mat4::IDENTITY.to_cols_array_2d(),
        }
    }
}

/// What the sky pass draws besides the gradient and the sun: an
/// [`Atmosphere`]'s rainbow and bolt of lightning, as the sky fragment shader's
/// `SkyEffects` reads them (fragment buffer 1 of the sky pass only).
///
/// Mirrors the shader's struct **byte for byte**: three `float4`s, 48 bytes.
/// All zeros (the [default](Self::default)) draws neither, and the sky pass
/// adds nothing to the gradient and the sun.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct SkyUniforms {
    /// `xyz`: unit vector toward the rainbow's centre; `w`: its strength, `0`
    /// for none. Offset 0.
    pub rainbow: [f32; 4],
    /// `xyz`: unit vector along the horizon toward the bolt's bearing; `w`:
    /// its height above the horizon, in radians. Offset 16.
    pub bolt: [f32; 4],
    /// `rgb`: the bolt's light, all zero for none; `w`: its seed, as a float
    /// (exact below 2²⁴, so taken modulo 65 536). Offset 32.
    pub bolt_light: [f32; 4],
}

impl SkyUniforms {
    /// The sky pass's view of `atmosphere`, which is taken to be in range
    /// ([`Atmosphere::sanitized`]): a rainbow of no strength and a bolt with no
    /// light are left out, as all zeros.
    pub fn from_atmosphere(atmosphere: &Atmosphere) -> Self {
        let mut sky = Self::default();
        if let Some(rainbow) = atmosphere.rainbow.filter(|r| r.strength > 0.0) {
            let centre = rainbow.toward_centre();
            sky.rainbow = [centre.x, centre.y, centre.z, rainbow.strength];
        }
        if let Some(bolt) = atmosphere.bolt.filter(|b| b.light.iter().any(|&l| l > 0.0)) {
            let toward = bolt.toward();
            sky.bolt = [toward.x, toward.y, toward.z, bolt.height_deg.to_radians()];
            let [r, g, b] = bolt.light;
            sky.bolt_light = [r, g, b, (bolt.seed % 65_536) as f32];
        }
        sky
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::size_of;

    #[test]
    fn vertex_is_36_bytes() {
        assert_eq!(size_of::<Vertex>(), 36);
    }

    #[test]
    fn uniforms_is_208_bytes() {
        // Three float4x4s (MVP, model, normal matrix) and the emissive float4,
        // matching the MSL struct.
        assert_eq!(size_of::<Uniforms>(), 208);
        assert_eq!(std::mem::offset_of!(Uniforms, model), 64);
        assert_eq!(std::mem::offset_of!(Uniforms, normal_matrix), 128);
        assert_eq!(std::mem::offset_of!(Uniforms, emissive), 192);
    }

    #[test]
    fn rotation_and_uniform_scale_keep_the_model_as_the_normal_matrix() {
        let model = Mat4::from_scale_rotation_translation(
            Vec3::splat(2.5),
            stickshift_math::glam::Quat::from_rotation_y(0.7),
            Vec3::new(1.0, -2.0, 3.0),
        );
        assert_eq!(normal_matrix(model), model);
        assert_eq!(normal_matrix(Mat4::IDENTITY), Mat4::IDENTITY);
    }

    #[test]
    fn non_uniform_scale_uses_the_inverse_transpose() {
        // A 45° slope squashed vertically: its true normal tips toward the
        // horizontal, while `model * n` would tip it toward the vertical.
        let model = Mat4::from_scale_rotation_translation(
            Vec3::new(1.0, 3.0, 1.0),
            stickshift_math::glam::Quat::from_rotation_y(0.5),
            Vec3::ZERO,
        );
        let n = Vec3::new(0.0, 1.0, 1.0).normalize();
        // The surface's tangents, carried by the model, stay perpendicular to the
        // carried normal only with the inverse-transpose.
        let tangents = [Vec3::X, Vec3::new(0.0, 1.0, -1.0)];
        let carried = normal_matrix(model).transform_vector3(n).normalize();
        let naive = model.transform_vector3(n).normalize();
        for t in tangents {
            let t = model.transform_vector3(t);
            assert!(carried.dot(t).abs() < 1e-5, "{carried} · {t}");
        }
        assert!(
            naive.dot(model.transform_vector3(tangents[1])).abs() > 0.5,
            "the naive transform should be measurably wrong here"
        );
        assert!((carried - naive).length() > 0.5);
    }

    #[test]
    fn a_singular_model_falls_back_to_the_model() {
        let flat = Mat4::from_scale(Vec3::new(1.0, 0.0, 1.0));
        assert_eq!(normal_matrix(flat), flat);
    }

    #[test]
    fn uniform_ring_stride_is_256_aligned_and_holds_uniforms() {
        // Apple GPU MTLBuffer offset requirement: every ring slot offset is a
        // multiple of 256, so the stride itself must be 256-aligned and large
        // enough to hold a `Uniforms`.
        assert_eq!(UNIFORM_RING_STRIDE % 256, 0);
        assert!(UNIFORM_RING_STRIDE >= size_of::<Uniforms>() as u64);
    }

    #[test]
    fn light_uniforms_is_256_bytes() {
        // Phong params (48 bytes) + sky/fog params (48) + shadow
        // params (16) + the camera block (a float3 + a float4x4, 80) + the
        // light view-projection (64), padded to Metal's constant-buffer
        // alignment (every float3 is 16-byte aligned).
        //
        // Grew from 128 with the sun/sky seam, which added the camera block and deleted the
        // dead `ground_height`; the shadow-map pass deleted the blob-shadow fields (32 bytes)
        // and added the shadow params + light matrix (80). Update this deliberately
        // and in lockstep with the MSL `Light` struct — never relax it to a bound.
        assert_eq!(size_of::<LightUniforms>(), 256);
    }

    #[test]
    fn light_uniforms_field_offsets_match_the_shader() {
        // The exact failure this file has already suffered: a padding mismatch that
        // shifted a `float3` and silently disabled the look stack, because the
        // shader happily reads whatever bytes sit at each offset. An MSL `float3`
        // occupies 16 bytes, so every one of these must be 16-byte aligned and land
        // where `Light` in `rasterization.metal` says it does.
        use std::mem::offset_of;
        assert_eq!(offset_of!(LightUniforms, direction), 0);
        assert_eq!(offset_of!(LightUniforms, color), 16);
        assert_eq!(offset_of!(LightUniforms, ambient_intensity), 32);
        assert_eq!(offset_of!(LightUniforms, diffuse_intensity), 36);
        assert_eq!(offset_of!(LightUniforms, specular_intensity), 40);
        assert_eq!(offset_of!(LightUniforms, shininess), 44);
        assert_eq!(offset_of!(LightUniforms, sky_top_color), 48);
        assert_eq!(offset_of!(LightUniforms, sky_horizon_color), 64);
        assert_eq!(offset_of!(LightUniforms, fog_density), 80);
        assert_eq!(offset_of!(LightUniforms, fog_start), 84);
        assert_eq!(offset_of!(LightUniforms, fog_height), 88);
        assert_eq!(offset_of!(LightUniforms, fog_falloff), 92);
        assert_eq!(offset_of!(LightUniforms, shadow_depth_bias), 96);
        assert_eq!(offset_of!(LightUniforms, shadow_receiver_slope_cap), 100);
        assert_eq!(offset_of!(LightUniforms, shadow_distance), 104);
        assert_eq!(offset_of!(LightUniforms, shadow_strength), 108);
        assert_eq!(offset_of!(LightUniforms, camera_position), 112);
        assert_eq!(offset_of!(LightUniforms, inverse_view_projection), 128);
        assert_eq!(offset_of!(LightUniforms, light_view_projection), 192);

        // Every float3 / float4x4 must be 16-byte aligned or MSL reads it shifted.
        for offset in [
            offset_of!(LightUniforms, direction),
            offset_of!(LightUniforms, color),
            offset_of!(LightUniforms, sky_top_color),
            offset_of!(LightUniforms, sky_horizon_color),
            offset_of!(LightUniforms, camera_position),
            offset_of!(LightUniforms, inverse_view_projection),
            offset_of!(LightUniforms, light_view_projection),
        ] {
            assert_eq!(offset % 16, 0, "offset {offset} is not 16-byte aligned");
        }
    }

    #[test]
    fn sky_uniforms_match_the_shaders_layout_and_draw_nothing_by_default() {
        use std::mem::{offset_of, size_of};
        assert_eq!(size_of::<SkyUniforms>(), 48);
        assert_eq!(offset_of!(SkyUniforms, rainbow), 0);
        assert_eq!(offset_of!(SkyUniforms, bolt), 16);
        assert_eq!(offset_of!(SkyUniforms, bolt_light), 32);
        assert_eq!(
            SkyUniforms::from_atmosphere(&Atmosphere::default()),
            SkyUniforms::default()
        );
    }

    #[test]
    fn sky_uniforms_carry_a_rainbow_and_a_bolt_and_leave_out_unseen_ones() {
        use stickshift_render_api::{Bolt, Rainbow};
        let rainbow = Rainbow {
            elevation_deg: -30.0,
            azimuth_deg: 90.0,
            strength: 0.5,
        };
        let bolt = Bolt {
            azimuth_deg: 180.0,
            height_deg: 30.0,
            seed: 65_537,
            light: [4.0, 4.0, 5.0],
        };
        let sky = SkyUniforms::from_atmosphere(&Atmosphere {
            rainbow: Some(rainbow),
            bolt: Some(bolt),
            ..Atmosphere::default()
        });
        let centre = rainbow.toward_centre();
        assert_eq!(sky.rainbow, [centre.x, centre.y, centre.z, 0.5]);
        assert!((sky.bolt[2] - 1.0).abs() < 1e-6, "toward the south, +Z");
        assert!((sky.bolt[3] - 30f32.to_radians()).abs() < 1e-6);
        assert_eq!(sky.bolt_light, [4.0, 4.0, 5.0, 1.0]);
        let unseen = SkyUniforms::from_atmosphere(&Atmosphere {
            rainbow: Some(Rainbow {
                strength: 0.0,
                ..rainbow
            }),
            bolt: Some(Bolt {
                light: [0.0; 3],
                ..bolt
            }),
            ..Atmosphere::default()
        });
        assert_eq!(unseen, SkyUniforms::default());
    }

    #[test]
    fn light_uniforms_fits_one_uniform_ring_slot() {
        // The light is uploaded once per frame into a ring slot, so it must fit
        // inside the 256-byte stride (which also keeps the fragment-buffer offset
        // 256-byte aligned, the Apple GPU requirement).
        assert!(size_of::<LightUniforms>() as u64 <= UNIFORM_RING_STRIDE);
    }

    #[test]
    fn material_uniforms_is_16_bytes() {
        // Must match `MaterialUniforms` (a single float4) in rasterization.metal.
        assert_eq!(size_of::<MaterialUniforms>(), 16);
    }

    #[test]
    fn light_uniforms_default_matches_reference() {
        let l = LightUniforms::default();
        assert_eq!(l.color, [1.0, 1.0, 1.0]);
        // the fill is now sky fill and the sun dominates (was 0.6 vs 0.8,
        // which left unlit faces at 43% of lit and read overcast).
        assert_eq!(l.ambient_intensity, 0.2);
        assert_eq!(l.diffuse_intensity, 0.8);
        assert!(l.ambient_intensity < l.diffuse_intensity * 0.5);
        assert_eq!(l.specular_intensity, 0.5);
        assert_eq!(l.shininess, 32.0);
    }

    #[test]
    fn light_uniforms_default_sun_comes_from_the_seam() {
        // One default sun in the engine: the backend's default light direction is
        // whatever `SunSky::default()` derives, never a second hardcoded vector.
        let l = LightUniforms::default();
        let sun = SunSky::default();
        assert_eq!(l.direction, sun.direction().to_array());
        assert_eq!(l.sky_top_color, sun.sky_zenith_color);
        assert_eq!(l.sky_horizon_color, sun.sky_horizon_color);
    }

    #[test]
    fn apply_sun_sky_takes_its_direction_from_the_seam_type() {
        // The single-source-of-truth property the sun disc depends on: what the
        // shader shades with is exactly `SunSky::direction()`, so the disc drawn at
        // that direction and the lighting can never disagree.
        let sun = SunSky {
            sun_elevation_deg: 32.0,
            sun_azimuth_deg: 284.0,
            sun_color: [1.0, 0.96, 0.88],
            sun_intensity: 1.15,
            sky_fill: 0.22,
            sky_zenith_color: [0.12, 0.28, 0.55],
            sky_horizon_color: [0.62, 0.68, 0.76],
        };
        let mut l = LightUniforms::default();
        l.apply_sun_sky(&sun);
        assert_eq!(l.direction, sun.direction().to_array());
        assert_eq!(l.color, sun.sun_color);
        assert_eq!(l.ambient_intensity, sun.sky_fill);
        assert_eq!(l.diffuse_intensity, sun.sun_intensity);
        assert_eq!(l.sky_top_color, sun.sky_zenith_color);
        assert_eq!(l.sky_horizon_color, sun.sky_horizon_color);
        // Untouched by the sun/sky: the fog + shadow look params keep their values.
        let base = LightUniforms::default();
        assert_eq!(l.fog_density, base.fog_density);
        assert_eq!(l.shadow_strength, base.shadow_strength);
        assert_eq!(l.shininess, base.shininess);
    }

    #[test]
    fn apply_camera_stores_the_position_and_the_inverted_matrix() {
        let mut l = LightUniforms::default();
        let eye = Vec3::new(3.0, 4.0, -5.0);
        let vp =
            Mat4::perspective_rh(1.0, 1.6, 0.1, 100.0) * Mat4::look_at_rh(eye, Vec3::ZERO, Vec3::Y);
        l.apply_camera(eye, vp);

        assert_eq!(l.camera_position, eye.to_array());
        // The stored matrix must actually invert the pushed one: round-tripping a
        // clip-space point through both returns it. A transposed or mis-ordered
        // store would break the sky's view ray silently.
        let inv = Mat4::from_cols_array_2d(&l.inverse_view_projection);
        let round_trip = vp * inv;
        for (a, b) in round_trip
            .to_cols_array()
            .iter()
            .zip(Mat4::IDENTITY.to_cols_array().iter())
        {
            assert!((a - b).abs() < 1e-4, "{round_trip:?} is not vp⁻¹");
        }
    }

    #[test]
    fn apply_shadow_fit_converts_the_world_unit_biases_to_map_depth() {
        use crate::shadow::{
            fit_shadow_frustum, SHADOW_DEPTH_BIAS_WORLD, SHADOW_MAP_SIZE,
            SHADOW_RECEIVER_SLOPE_CAP_WORLD,
        };
        let vp = Mat4::perspective_rh(0.8, 1.6, 0.1, 100.0)
            * Mat4::look_at_rh(Vec3::new(0.0, 6.0, 12.0), Vec3::ZERO, Vec3::Y);
        let mut l = LightUniforms::default();
        let fit = fit_shadow_frustum(vp, Vec3::from(l.direction), 55.0, SHADOW_MAP_SIZE, None);
        l.apply_shadow_fit(&fit);
        assert_eq!(
            l.light_view_projection,
            fit.light_view_projection.to_cols_array_2d()
        );
        // A world-unit bias becomes a map-depth bias by dividing by the depth range
        // (the orthographic depth is linear in distance along the light).
        assert!((l.shadow_depth_bias * fit.depth_range - SHADOW_DEPTH_BIAS_WORLD).abs() < 1e-6);
        assert!(
            (l.shadow_receiver_slope_cap * fit.depth_range - SHADOW_RECEIVER_SLOPE_CAP_WORLD).abs()
                < 1e-6
        );
        assert_eq!(l.shadow_distance, 55.0);
    }

    #[test]
    fn identity_view_projection_inverts_to_identity() {
        // The backend's pre-first-camera state, and the state the screen-space
        // overlay reference renders in: the sky's unprojection must degenerate to a
        // constant forward ray rather than producing NaNs.
        let l = LightUniforms::default();
        assert_eq!(l.inverse_view_projection, Mat4::IDENTITY.to_cols_array_2d());
    }
}
