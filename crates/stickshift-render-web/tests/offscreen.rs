// Copyright (c) 2026 Parsa Bagheri
//
// This software is released under the Apache-2.0 License.

//! The WebGPU backend keeps the seam's contract: what it draws, what it
//! ignores, what it counts, and how it grows. Rendered offscreen on whatever
//! GPU wgpu finds (skipped without one; see `common::no_gpu`). wgpu panics on
//! any validation error, so every test here also checks the frame was valid.

mod common;

use common::{
    camera, cube, offscreen, out_of_sight, pixel, textured_cube, Scene, HEIGHT, SCENES, WIDTH,
};
use stickshift_math::glam::{Mat4, Vec3};
use stickshift_math::Transform;
use stickshift_render_api::{
    ColorSpace, EmitterParams, FrameRecorder, Light, MaterialParams, OverlayQuad, ParticleSystem,
    PipelineDescriptor, PipelineKind, RenderDevice, RenderSettings, ShadowQuality, TextureData,
    MAX_LIGHTS,
};

#[test]
fn every_scene_renders_something() {
    for scene in SCENES {
        let Some(mut r) = offscreen() else { return };
        scene.render(&mut r);
        let pixels = r.read_pixels().expect("an offscreen frame");
        assert_eq!(pixels.len(), (WIDTH * HEIGHT * 4) as usize);
        let distinct = pixels
            .chunks_exact(4)
            .collect::<std::collections::HashSet<_>>()
            .len();
        assert!(distinct > 8, "{scene:?} rendered only {distinct} colours");
        assert!(
            pixels.chunks_exact(4).all(|p| p[3] == 255),
            "{scene:?} left a pixel transparent"
        );
    }
}

#[test]
fn the_box_is_red_against_the_sky() {
    let Some(mut r) = offscreen() else { return };
    Scene::LitBox.render(&mut r);
    let pixels = r.read_pixels().expect("an offscreen frame");
    let [b, g, red, _] = pixel(&pixels, WIDTH / 2, HEIGHT / 2);
    assert!(
        red > 120 && red > 2 * g && red > 2 * b,
        "the centre is the red box: {red} {g} {b}"
    );
    let [b, g, red, _] = pixel(&pixels, 1, 1);
    assert!(b > red && b > 120, "the corner is blue sky: {red} {g} {b}");
    assert_eq!(r.frame_stats().map(|s| s.draws), Some(1));
}

#[test]
fn nothing_is_drawn_outside_a_frame() {
    let Some(mut r) = offscreen() else { return };
    let vertex_color = r.create_pipeline(&PipelineDescriptor::new(PipelineKind::VertexColor));
    let mesh = cube(&mut r, [1.0, 0.0, 0.0]);
    // Before any frame, and between frames: all ignored.
    r.set_pipeline(vertex_color);
    r.draw_mesh(mesh, &Transform::identity(), &MaterialParams::default());
    r.draw_overlay_quad(&OverlayQuad::solid([0.0, 0.0, 10.0, 10.0], [1.0; 4]));
    r.add_light(&Light::point(Vec3::ZERO, [1.0; 3], 1.0, 1.0));
    r.submit();
    assert_eq!(
        r.submitted_frame_count(),
        0,
        "a submit with no frame open does nothing"
    );
    r.begin_frame();
    r.begin_frame();
    r.submit();
    assert_eq!(
        r.submitted_frame_count(),
        1,
        "a second begin_frame continues the open frame"
    );
    let stats = r.frame_stats().expect("stats");
    assert_eq!((stats.draws, stats.overlay_quads, stats.lights), (0, 0, 0));
}

#[test]
fn stale_handles_and_mismatched_layouts_draw_nothing() {
    let Some(mut r) = offscreen() else { return };
    let textured = r.create_pipeline(&PipelineDescriptor::new(PipelineKind::Textured));
    let vertex_color = r.create_pipeline(&PipelineDescriptor::new(PipelineKind::VertexColor));
    let kept = cube(&mut r, [1.0, 0.0, 0.0]);
    let freed = cube(&mut r, [0.0, 1.0, 0.0]);
    r.destroy_mesh(freed);
    r.destroy_pipeline(vertex_color);

    r.begin_frame();
    r.set_pipeline(textured);
    // A vertex-colour mesh on the textured pipeline is rejected and counted.
    r.draw_mesh(kept, &Transform::identity(), &MaterialParams::default());
    // A freed pipeline leaves the selection alone; a freed mesh draws nothing.
    r.set_pipeline(vertex_color);
    r.draw_mesh(freed, &Transform::identity(), &MaterialParams::default());
    r.submit();
    assert_eq!(r.rejected_draw_count(), 1);
    let stats = r.frame_stats().expect("stats");
    assert_eq!((stats.draws, stats.meshes), (0, 1));
}

#[test]
fn a_frame_can_hold_more_draws_than_the_buffer_starts_with() {
    let Some(mut r) = offscreen() else { return };
    let vertex_color = r.create_pipeline(&PipelineDescriptor::new(PipelineKind::VertexColor));
    let hidden = cube(&mut r, [0.0, 0.0, 1.0]);
    let last = cube(&mut r, [0.0, 1.0, 0.0]);
    let mut camera = stickshift_camera::Camera::new(WIDTH as f32 / HEIGHT as f32);
    camera.set_position(Vec3::new(0.0, 0.0, 3.0));
    camera.set_target(Vec3::ZERO);
    r.set_view_projection(camera.view_projection_matrix());
    r.set_camera_position(camera.position());
    r.begin_frame();
    r.set_pipeline(vertex_color);
    // 3000 draws behind the camera, then one in view: its uniforms sit past the
    // buffer's first 1024 slots, so it shows only if the buffer grew.
    for _ in 0..3000 {
        r.draw_mesh(
            hidden,
            &Transform::from_position(Vec3::new(0.0, 0.0, 10.0)),
            &MaterialParams::default(),
        );
    }
    r.draw_mesh(last, &Transform::identity(), &MaterialParams::default());
    r.submit();
    let pixels = r.read_pixels().expect("an offscreen frame");
    let [b, g, red, _] = pixel(&pixels, WIDTH / 2, HEIGHT / 2);
    assert!(
        g > 2 * red && g > 2 * b,
        "the 3001st draw is the green cube in view: {red} {g} {b}"
    );
    assert_eq!(r.frame_stats().map(|s| s.draws), Some(3001));
}

#[test]
fn a_frame_can_hold_thousands_of_overlay_quads() {
    let Some(mut r) = offscreen() else { return };
    r.begin_frame();
    for _ in 0..2000 {
        r.draw_overlay_quad(&OverlayQuad::solid(
            [0.0, 0.0, 1.0, 1.0],
            [0.0, 0.0, 0.0, 0.0],
        ));
    }
    // The last quad, past the buffer's starting size, covers the frame white.
    r.draw_overlay_quad(&OverlayQuad::solid(
        [0.0, 0.0, WIDTH as f32, HEIGHT as f32],
        [1.0; 4],
    ));
    r.submit();
    let pixels = r.read_pixels().expect("an offscreen frame");
    assert!(pixels.chunks_exact(4).all(|p| p == [255, 255, 255, 255]));
    assert_eq!(r.frame_stats().map(|s| s.overlay_quads), Some(2001));
}

#[test]
fn lights_past_the_budget_are_dropped_and_counted() {
    let Some(mut r) = offscreen() else { return };
    r.begin_frame();
    for i in 0..MAX_LIGHTS + 10 {
        r.add_light(&Light::point(
            Vec3::new(i as f32, 0.0, -5.0),
            [1.0; 3],
            1.0,
            2.0,
        ));
    }
    r.add_light(&Light::point(Vec3::ZERO, [1.0; 3], f32::NAN, 1.0));
    r.submit();
    assert_eq!(r.dropped_light_count(), 10);
    assert_eq!(r.rejected_light_count(), 1);
    let stats = r.frame_stats().expect("stats");
    assert_eq!(
        (stats.lights, stats.dropped_lights),
        (MAX_LIGHTS as u32 + 10, 10)
    );
}

#[test]
fn turning_shadows_off_frees_the_map_and_removes_the_shadow() {
    let Some(mut with) = offscreen() else { return };
    let Some(mut without) = offscreen() else {
        return;
    };
    assert_eq!(with.shadow_map_size(), 4096, "High is the default");
    without.set_render_settings(&RenderSettings {
        shadows: ShadowQuality::Off,
        ..RenderSettings::default()
    });
    assert_eq!(without.shadow_map_size(), 1);
    Scene::Shadows.render(&mut with);
    Scene::Shadows.render(&mut without);
    let (with, without) = (with.read_pixels().unwrap(), without.read_pixels().unwrap());
    let luma = |p: &[u8]| {
        p.chunks_exact(4)
            .map(|p| u32::from(p[0]) + u32::from(p[1]) + u32::from(p[2]))
            .sum::<u32>()
    };
    assert!(
        luma(&without) > luma(&with),
        "without shadows the frame is brighter"
    );
}

#[test]
fn particles_are_drawn_and_go_when_they_die() {
    let Some(mut with) = offscreen() else { return };
    let Some(mut without) = offscreen() else {
        return;
    };
    assert_eq!(with.particle_error(), None, "the particle pipelines build");
    // A burst of big white points in front of the box, lit up at once.
    let emitter = with.create_emitter(&EmitterParams {
        lifetime: [0.5, 0.5],
        speed: [0.0, 0.0],
        radius: 0.4,
        size: [0.5, 0.5],
        color: [[2.0, 2.0, 2.0, 1.0], [2.0, 2.0, 2.0, 1.0]],
        ..EmitterParams::default()
    });
    with.place_emitter(
        emitter,
        &Transform::from_position(Vec3::new(0.0, 0.0, 1.0)),
        Vec3::ZERO,
    );
    with.emit(emitter, 40);
    with.advance_particles(1.0 / 60.0);
    with.shift_particles(Vec3::new(0.0, 0.0, 0.1));
    Scene::LitBox.render(&mut with);
    Scene::LitBox.render(&mut without);
    let lit = with.read_pixels().expect("a frame");
    let plain = without.read_pixels().expect("a frame");
    let brighter = lit
        .chunks_exact(4)
        .zip(plain.chunks_exact(4))
        .filter(|(a, b)| a[..3].iter().zip(&b[..3]).all(|(x, y)| x >= y) && a != b)
        .count();
    assert!(
        brighter > (WIDTH * HEIGHT / 20) as usize,
        "additive particles brighten the frame: {brighter} pixels"
    );

    // Past their half second they are gone, and the frame is as without.
    for _ in 0..40 {
        with.advance_particles(1.0 / 60.0);
        Scene::LitBox.render(&mut with);
    }
    with.destroy_emitter(emitter);
    Scene::LitBox.render(&mut without);
    assert_eq!(with.read_pixels(), without.read_pixels());
}

#[test]
fn textures_take_any_size_up_to_the_limit() {
    let Some(mut r) = offscreen() else { return };
    // Zero sides become 1; empty pixels allocate without uploading; odd sizes
    // get a full mip chain.
    for (width, height, bytes) in [(0, 0, 0), (3, 5, 0), (7, 3, 7 * 3 * 4), (256, 1, 256 * 4)] {
        let rgba8 = vec![128u8; bytes];
        r.create_texture(&TextureData {
            width,
            height,
            rgba8: &rgba8,
            color_space: ColorSpace::Srgb,
        });
    }
    assert_eq!(r.frame_stats().map(|s| s.textures), Some(4));
}

#[test]
fn a_texture_short_of_pixels_panics() {
    let Some(mut r) = offscreen() else { return };
    let short = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        r.create_texture(&TextureData {
            width: 4,
            height: 4,
            rgba8: &[0; 8],
            color_space: ColorSpace::Linear,
        })
    }));
    let message = short.expect_err("8 bytes cannot fill a 4x4 texture");
    let message = message
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| message.downcast_ref::<&str>().copied())
        .unwrap_or_default();
    assert!(message.contains("bytes of RGBA8"), "{message}");
}

#[test]
fn an_offscreen_target_keeps_its_size() {
    let Some(mut r) = offscreen() else { return };
    r.resize_surface(10, 10, 2.0);
    assert_eq!(r.surface_size(), (WIDTH, HEIGHT));
    assert_eq!(r.surface_scale(), 2.0);
    r.set_safe_area_insets([1.0, 2.0, 3.0, 4.0]);
    assert_eq!(r.safe_area_insets(), [1.0, 2.0, 3.0, 4.0]);
    assert!(
        !r.color_format().is_srgb(),
        "the shaders encode sRGB themselves"
    );
}

#[test]
fn a_draw_matrix_and_a_transform_draw_alike() {
    let Some(mut a) = offscreen() else { return };
    let Some(mut b) = offscreen() else { return };
    for (r, by_matrix) in [(&mut a, false), (&mut b, true)] {
        let vertex_color = r.create_pipeline(&PipelineDescriptor::new(PipelineKind::VertexColor));
        let mesh = cube(r, [0.2, 0.5, 0.9]);
        let mut camera = stickshift_camera::Camera::new(WIDTH as f32 / HEIGHT as f32);
        camera.set_position(Vec3::new(1.0, 1.0, 3.0));
        camera.set_target(Vec3::ZERO);
        r.set_view_projection(camera.view_projection_matrix());
        r.begin_frame();
        r.set_pipeline(vertex_color);
        let at = Vec3::new(0.2, -0.1, 0.0);
        if by_matrix {
            r.draw_mesh_matrix(mesh, Mat4::from_translation(at), &MaterialParams::default());
        } else {
            r.draw_mesh(
                mesh,
                &Transform::from_position(at),
                &MaterialParams::default(),
            );
        }
        r.submit();
    }
    assert_eq!(a.read_pixels(), b.read_pixels());
}

#[test]
fn each_pass_draws_only_what_it_can_see() {
    let Some(mut plain) = offscreen() else { return };
    let Some(mut r) = offscreen() else { return };
    out_of_sight(&mut plain, false);
    out_of_sight(&mut r, true);
    assert_eq!(
        r.frame_stats().map(|s| s.draws),
        Some(4),
        "every draw counts"
    );
    assert_eq!(
        r.scene_draw_count(),
        2,
        "the camera sees the floor and cube"
    );
    assert_eq!(
        r.shadow_draw_count(),
        3,
        "the sun sees those and the cube behind the camera, not the far one"
    );
    assert_eq!(
        r.read_pixels(),
        plain.read_pixels(),
        "what was left out changes no pixel"
    );

    r.set_render_settings(&RenderSettings {
        shadows: ShadowQuality::Off,
        ..RenderSettings::default()
    });
    out_of_sight(&mut r, true);
    assert_eq!((r.scene_draw_count(), r.shadow_draw_count()), (2, 0));
}

#[test]
fn what_a_frame_lets_go_of_mid_frame_waits_for_its_submit() {
    let Some(mut r) = offscreen() else { return };
    let textured = r.create_pipeline(&PipelineDescriptor::new(PipelineKind::Textured));
    let mesh = textured_cube(&mut r);
    let texture = r.create_texture(&TextureData {
        width: 2,
        height: 2,
        rgba8: &[230u8, 20, 20, 255].repeat(4),
        color_space: ColorSpace::Srgb,
    });
    camera(&mut r, Vec3::new(0.0, 0.0, 3.0), Vec3::ZERO);
    r.begin_frame();
    r.set_pipeline(textured);
    r.bind_texture(texture);
    r.draw_mesh(mesh, &Transform::identity(), &MaterialParams::default());
    // Freed, and the shadow map replaced, after the draw that uses them:
    // the frame still draws with them (wgpu would panic on a destroyed one).
    r.destroy_mesh(mesh);
    r.destroy_texture(texture);
    r.set_render_settings(&RenderSettings {
        shadows: ShadowQuality::Low,
        ..RenderSettings::default()
    });
    r.submit();
    let pixels = r.read_pixels().expect("an offscreen frame");
    let [b, g, red, _] = pixel(&pixels, WIDTH / 2, HEIGHT / 2);
    assert!(red > 2 * g && red > 2 * b, "the red cube: {red} {g} {b}");

    // The next frame cannot draw them; destroyed between frames, a mesh goes
    // at once.
    let other = cube(&mut r, [0.1, 0.9, 0.1]);
    r.destroy_mesh(other);
    r.begin_frame();
    r.set_pipeline(textured);
    r.bind_texture(texture);
    r.draw_mesh(mesh, &Transform::identity(), &MaterialParams::default());
    r.submit();
    assert_eq!(
        r.frame_stats().map(|s| (s.draws, s.meshes, s.textures)),
        Some((0, 0, 0))
    );
    let pixels = r.read_pixels().expect("an offscreen frame");
    let [b, _, red, _] = pixel(&pixels, WIDTH / 2, HEIGHT / 2);
    assert!(b > red, "only sky: {red} {b}");
}
