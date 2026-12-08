// Copyright (c) 2026 Parsa Bagheri
//
// This software is released under the Apache-2.0 License.

//! The WebGPU backend renders as the Metal backend does.
//!
//! Each scene in `common` is rendered offscreen through both backends on this
//! Mac (the WebGPU one on wgpu's Metal backend, so the same GPU rasterizes
//! both) and the two frames are compared pixel by pixel. They are not
//! bit-identical: the WGSL is compiled to MSL by naga rather than hand-written,
//! and mips are built on the CPU rather than by Metal's blit, so a few values
//! round the other way. They must agree to within [`Tolerance`], which a
//! missing feature (no shadow, no light, the wrong sky) breaks by far.
//!
//! Set `STICKSHIFT_PARITY_DUMP` to a directory to write each pair of frames
//! there as PNGs, with an amplified difference image, for a look.

#![cfg(target_os = "macos")]

mod common;

use common::{Scene, HEIGHT, WIDTH};
use stickshift_render::MetalRenderer;

/// How far apart two frames of one scene may be. `d` is a pixel's largest
/// channel difference, out of 255.
struct Tolerance {
    /// The mean of `d` over the frame.
    mean: f64,
    /// The share of pixels with `d > 4`.
    over_4: f64,
    /// The largest `d` anywhere.
    max: u8,
}

/// What every scene is held to.
const TOLERANCE: Tolerance = Tolerance {
    mean: 0.5,
    over_4: 0.01,
    max: 48,
};

/// How two frames differ: see [`Tolerance`].
#[derive(Debug)]
struct Difference {
    mean: f64,
    over_4: f64,
    max: u8,
}

fn difference(a: &[u8], b: &[u8]) -> Difference {
    assert_eq!(a.len(), b.len(), "frames of different sizes");
    let d: Vec<u8> = a
        .chunks_exact(4)
        .zip(b.chunks_exact(4))
        .map(|(p, q)| {
            p.iter()
                .zip(q)
                .take(3)
                .map(|(x, y)| x.abs_diff(*y))
                .max()
                .unwrap_or(0)
        })
        .collect();
    let n = d.len() as f64;
    Difference {
        mean: d.iter().map(|&v| f64::from(v)).sum::<f64>() / n,
        over_4: d.iter().filter(|&&v| v > 4).count() as f64 / n,
        max: d.iter().copied().max().unwrap_or(0),
    }
}

/// Write the two frames and their difference (×8) to `$STICKSHIFT_PARITY_DUMP`.
fn dump(name: &str, metal: &[u8], web: &[u8]) {
    let Some(dir) = std::env::var_os("STICKSHIFT_PARITY_DUMP") else {
        return;
    };
    let dir = std::path::PathBuf::from(dir);
    std::fs::create_dir_all(&dir).expect("the dump directory");
    let rgba = |bgra: &[u8]| -> Vec<u8> {
        bgra.chunks_exact(4)
            .flat_map(|p| [p[2], p[1], p[0], 255])
            .collect()
    };
    let diff: Vec<u8> = metal
        .chunks_exact(4)
        .zip(web.chunks_exact(4))
        .flat_map(|(p, q)| {
            let c = |i: usize| p[i].abs_diff(q[i]).saturating_mul(8);
            [c(2), c(1), c(0), 255]
        })
        .collect();
    for (which, pixels) in [("metal", rgba(metal)), ("web", rgba(web)), ("diff", diff)] {
        let path = dir.join(format!("{name}-{which}.png"));
        image::save_buffer(&path, &pixels, WIDTH, HEIGHT, image::ColorType::Rgba8)
            .expect("writing a PNG");
    }
}

fn check(scene: Scene) {
    compare(
        &format!("{scene:?}"),
        |r| scene.render(r),
        |r| scene.render(r),
    );
}

/// Render through both backends, `metal` and `web` drawing the same frames,
/// and hold the last of each to [`TOLERANCE`].
fn compare(
    name: &str,
    metal_frames: impl FnOnce(&mut MetalRenderer),
    web_frames: impl FnOnce(&mut stickshift_render_web::WebGpuRenderer),
) {
    let Some(mut web) = common::offscreen() else {
        return;
    };
    let Some(mut metal) = MetalRenderer::new_offscreen(WIDTH, HEIGHT) else {
        common::no_gpu("no Metal device");
        return;
    };
    metal_frames(&mut metal);
    web_frames(&mut web);
    let metal = metal.read_pixels().expect("an offscreen Metal frame");
    let web = web.read_pixels().expect("an offscreen WebGPU frame");
    dump(name, &metal, &web);

    let distinct = web
        .chunks_exact(4)
        .collect::<std::collections::HashSet<_>>()
        .len();
    assert!(
        distinct > 8,
        "{name}: the WebGPU frame is nearly blank ({distinct} colours)"
    );
    let d = difference(&metal, &web);
    eprintln!("{name}: {d:?}");
    assert!(
        d.mean <= TOLERANCE.mean && d.over_4 <= TOLERANCE.over_4 && d.max <= TOLERANCE.max,
        "{name}: the WebGPU frame differs from the Metal one by {d:?} (allowed: mean {}, \
         share over 4 {}, max {}); set STICKSHIFT_PARITY_DUMP=<dir> to see both",
        TOLERANCE.mean,
        TOLERANCE.over_4,
        TOLERANCE.max,
    );
}

#[test]
fn a_lit_box_matches_metal() {
    check(Scene::LitBox);
}

#[test]
fn textures_match_metal() {
    check(Scene::Textured);
}

#[test]
fn the_overlay_matches_metal() {
    check(Scene::Overlay);
}

#[test]
fn the_sun_matches_metal() {
    check(Scene::Sun);
}

#[test]
fn shadows_match_metal() {
    check(Scene::Shadows);
}

#[test]
fn point_and_spot_lights_match_metal() {
    check(Scene::Lights);
}

#[test]
fn clear_coat_and_emission_match_metal() {
    check(Scene::ClearCoat);
}

#[test]
fn the_rainbow_and_lightning_match_metal() {
    check(Scene::Atmosphere);
}

#[test]
fn fog_matches_metal() {
    check(Scene::Fog);
}

#[test]
fn particles_match_metal() {
    compare(
        "Particles",
        |r| common::particles(r, 30),
        |r| common::particles(r, 30),
    );
}

#[test]
fn culling_matches_metal() {
    compare(
        "OutOfSight",
        |r| common::out_of_sight(r, true),
        |r| common::out_of_sight(r, true),
    );
}

#[test]
fn metal_draws_in_each_pass_only_what_it_can_see() {
    let Some(mut plain) = MetalRenderer::new_offscreen(WIDTH, HEIGHT) else {
        common::no_gpu("no Metal device");
        return;
    };
    let Some(mut r) = MetalRenderer::new_offscreen(WIDTH, HEIGHT) else {
        return;
    };
    common::out_of_sight(&mut plain, false);
    common::out_of_sight(&mut r, true);
    use stickshift_render_api::RenderDevice;
    assert_eq!(
        r.frame_stats().map(|s| s.draws),
        Some(4),
        "every draw counts"
    );
    assert_eq!((r.scene_draw_count(), r.shadow_draw_count()), (2, 3));
    assert_eq!(
        r.read_pixels(),
        plain.read_pixels(),
        "what was left out changes no pixel"
    );
}
