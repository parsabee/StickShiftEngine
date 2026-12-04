// Copyright (c) 2026 Parsa Bagheri
//
// This software is released under the Apache-2.0 License.
//
// Colour management shared by the scene and overlay shaders: linear -> ACES
// tonemap -> sRGB encode. Prepended to each module (`src/pipelines.rs`).
//
// A port of the same functions in `stickshift-render`'s `rasterization.metal`:
// the two backends must present a linear colour as the same bytes.

/// Narkowicz ACES filmic tonemap approximation, operating on linear HDR colour.
fn aces_tonemap(x: vec3<f32>) -> vec3<f32> {
    let a = 2.51;
    let b = 0.03;
    let c = 2.43;
    let d = 0.59;
    let e = 0.14;
    return clamp((x * (a * x + b)) / (x * (c * x + d) + e), vec3(0.0), vec3(1.0));
}

/// Encode a linear colour to sRGB (per-channel gamma). Every colour target is
/// *Unorm* (not `-srgb`), so the shaders encode explicitly, as Metal's do.
fn linear_to_srgb(c: vec3<f32>) -> vec3<f32> {
    let lo = c * 12.92;
    let hi = 1.055 * pow(max(c, vec3(1e-5)), vec3(1.0 / 2.4)) - 0.055;
    return select(hi, lo, c <= vec3(0.0031308));
}

/// Full present transform: tonemap a linear HDR colour and sRGB-encode it.
fn present_color(linear_hdr: vec3<f32>) -> vec3<f32> {
    return linear_to_srgb(aces_tonemap(linear_hdr));
}
