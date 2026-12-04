// Copyright (c) 2026 Parsa Bagheri
//
// This software is released under the Apache-2.0 License.
//
// The 2D overlay / HUD pass: screen-space quads drawn after the 3D scene,
// orthographic, no depth test or write, alpha blended. Positions arrive in
// pixels with the origin at the target's top-left. `mode` selects how the texel
// is used (`OverlayFill` on the Rust side):
//   0 = solid    (ignore the texture, use the vertex colour)
//   1 = textured (sample RGBA, multiply by the vertex colour)
//   2 = SDF      (distance in .r -> crisp coverage, tinted by the vertex colour)
//   3 = textured from an sRGB texture (re-encoded, so it matches mode 1's bytes)
//
// A port of the overlay functions in `stickshift-render`'s `rasterization.metal`.

/// The target size the ortho mapping divides by, in pixels.
struct OverlayUniforms {
    viewport_size: vec2<f32>,
    _pad: vec2<f32>,
};

@group(0) @binding(0) var<uniform> overlay: OverlayUniforms;
@group(1) @binding(0) var atlas: texture_2d<f32>;
@group(1) @binding(1) var atlas_sampler: sampler;

struct OverlayVertexIn {
    @location(0) position: vec2<f32>,
    @location(1) uv: vec2<f32>,
    @location(2) color: vec4<f32>,
    @location(3) mode: f32,
};

struct OverlayVertexOut {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) color: vec4<f32>,
    @location(2) mode: f32,
};

/// Pixels (origin top-left, +Y down) -> NDC.
@vertex
fn overlay_vertex_main(vertex: OverlayVertexIn) -> OverlayVertexOut {
    var output: OverlayVertexOut;
    let unit = vertex.position / overlay.viewport_size;
    output.position = vec4(unit.x * 2.0 - 1.0, 1.0 - unit.y * 2.0, 0.0, 1.0);
    output.uv = vertex.uv;
    output.color = vertex.color;
    output.mode = vertex.mode;
    return output;
}

/// Display-referred output: the overlay composites over the tonemapped scene,
/// so it does not run the scene's tonemap.
@fragment
fn overlay_fragment_main(fragment: OverlayVertexOut) -> @location(0) vec4<f32> {
    // Sampled and differentiated before any branch: WGSL allows both only in
    // uniform control flow, which a branch on the per-vertex mode is not. A
    // solid quad samples a 1x1 white texture and ignores it.
    let sampled = textureSample(atlas, atlas_sampler, fragment.uv);
    let width = max(fwidth(sampled.r), 1e-4);

    if (fragment.mode < 0.5) {
        return fragment.color;
    }
    if (fragment.mode < 1.5) {
        return sampled * fragment.color;
    }
    if (fragment.mode > 2.5) {
        // The sampler decoded an sRGB texture to linear, but the overlay is
        // display-referred: re-encode to the stored colours.
        return vec4(linear_to_srgb(sampled.rgb), sampled.a) * fragment.color;
    }
    // SDF text: signed distance in .r, 0.5 being the edge, antialiased over the
    // field's own screen-space gradient so glyphs stay crisp at any scale.
    let coverage = smoothstep(0.5 - width, 0.5 + width, sampled.r);
    return vec4(fragment.color.rgb, fragment.color.a * coverage);
}
