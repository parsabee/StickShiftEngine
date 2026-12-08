// Copyright (c) 2026 Parsa Bagheri
//
// This software is released under the Apache-2.0 License.

//! Scenes the WebGPU backend's tests render, written against the seam alone so
//! the same scene renders through any backend (the parity tests render each
//! through the Metal backend too), and what a test does without a GPU.

// Each test binary compiles this module and uses only part of it.
#![allow(dead_code)]

use std::io::Write;

use stickshift_camera::Camera;
use stickshift_math::glam::{Mat4, Quat, Vec3};
use stickshift_math::Transform;
use stickshift_render_api::{
    Atmosphere, Bolt, ColorSpace, EmitterParams, Floor, FrameRecorder, Light, MaterialParams,
    MeshData, MeshHandle, OverlayFill, OverlayQuad, ParticleBlend, ParticleFacing, ParticleSystem,
    PipelineDescriptor, PipelineHandle, PipelineKind, Rainbow, RenderDevice, SunSky, TextureData,
};
use stickshift_render_web::WebGpuRenderer;

/// The size every scene renders at: small, so the tests are quick, and not
/// square, so a swapped axis shows.
pub const WIDTH: u32 = 96;
/// See [`WIDTH`].
pub const HEIGHT: u32 = 64;

/// A WebGPU renderer drawing offscreen at `WIDTH` × `HEIGHT`, or `None` (after
/// [`no_gpu`]) where there is no adapter.
pub fn offscreen() -> Option<WebGpuRenderer> {
    match pollster::block_on(WebGpuRenderer::new_offscreen(WIDTH, HEIGHT)) {
        Ok(renderer) => Some(renderer),
        Err(e) => {
            no_gpu(&e.to_string());
            None
        }
    }
}

/// Report that the calling test cannot run: there is no GPU. With
/// `STICKSHIFT_REQUIRE_GPU=1` (CI sets it) that fails the test instead, so a
/// runner without a GPU cannot pass the suite having checked nothing.
pub fn no_gpu(why: &str) {
    let test = std::thread::current()
        .name()
        .unwrap_or("a GPU test")
        .to_owned();
    let required = std::env::var("STICKSHIFT_REQUIRE_GPU")
        .is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
    assert!(
        !required,
        "{test}: no GPU ({why}), and STICKSHIFT_REQUIRE_GPU is set"
    );
    let _ = writeln!(std::io::stderr(), "SKIPPED {test}: no GPU ({why})");
}

/// The BGRA pixel at (`x`, `y`) of a `WIDTH`-wide frame.
pub fn pixel(pixels: &[u8], x: u32, y: u32) -> [u8; 4] {
    let i = ((y * WIDTH + x) * 4) as usize;
    [pixels[i], pixels[i + 1], pixels[i + 2], pixels[i + 3]]
}

/// Every scene, for the tests that render them all.
pub const SCENES: [Scene; 9] = [
    Scene::LitBox,
    Scene::Textured,
    Scene::Overlay,
    Scene::Sun,
    Scene::Shadows,
    Scene::Lights,
    Scene::ClearCoat,
    Scene::Atmosphere,
    Scene::Fog,
];

/// One frame's worth of content, each exercising part of the renderer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scene {
    /// A rotated vertex-coloured cube under the default sun: lighting,
    /// specular, the sky behind it.
    LitBox,
    /// A ground plane under an sRGB checker texture, receding so the far rows
    /// sample small mips, and a textured cube with a base-colour factor.
    Textured,
    /// The 2D overlay over an empty sky: solid, textured (linear and sRGB),
    /// SDF and overlapping translucent quads.
    Overlay,
    /// An empty frame looking at a low sun: the disc, its glow, the gradient.
    Sun,
    /// A cube floating over a ground split between both pipelines, under a
    /// low sun: the shadow pass and its filtering.
    Shadows,
    /// Dusk: a ground and cubes lit by a point light and a spot light.
    Lights,
    /// A dark clear-coated cube and an emissive one.
    ClearCoat,
    /// A rainbow and a bolt of lightning in the sky.
    Atmosphere,
    /// A row of cubes running into the distance fog.
    Fog,
}

impl Scene {
    /// Render this scene as one frame into `r`.
    pub fn render<R: RenderDevice + FrameRecorder>(self, r: &mut R) {
        match self {
            Self::LitBox => lit_box(r),
            Self::Textured => textured(r),
            Self::Overlay => overlay(r),
            Self::Sun => sun(r),
            Self::Shadows => shadows(r),
            Self::Lights => lights(r),
            Self::ClearCoat => clear_coat(r),
            Self::Atmosphere => atmosphere(r),
            Self::Fog => fog(r),
        }
    }
}

pub fn camera<R: FrameRecorder>(r: &mut R, position: Vec3, target: Vec3) {
    let mut camera = Camera::new(WIDTH as f32 / HEIGHT as f32);
    camera.set_position(position);
    camera.set_target(target);
    r.set_view_projection(camera.view_projection_matrix());
    r.set_camera_position(camera.position());
}

fn pipelines<R: RenderDevice>(r: &mut R) -> (PipelineHandle, PipelineHandle) {
    (
        r.create_pipeline(&PipelineDescriptor::new(PipelineKind::VertexColor)),
        r.create_pipeline(&PipelineDescriptor::new(PipelineKind::Textured)),
    )
}

/// Pack floats as the seam's raw vertex bytes.
fn pack(floats: &[f32]) -> Vec<u8> {
    floats.iter().flat_map(|f| f.to_ne_bytes()).collect()
}

/// A unit cube on the vertex-colour layout.
pub fn cube<R: RenderDevice>(r: &mut R, color: [f32; 3]) -> MeshHandle {
    let faces: [([f32; 3], [f32; 3], [f32; 3]); 6] = [
        ([0.0, 0.0, 1.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]),
        ([0.0, 0.0, -1.0], [-1.0, 0.0, 0.0], [0.0, 1.0, 0.0]),
        ([1.0, 0.0, 0.0], [0.0, 0.0, -1.0], [0.0, 1.0, 0.0]),
        ([-1.0, 0.0, 0.0], [0.0, 0.0, 1.0], [0.0, 1.0, 0.0]),
        ([0.0, 1.0, 0.0], [1.0, 0.0, 0.0], [0.0, 0.0, -1.0]),
        ([0.0, -1.0, 0.0], [1.0, 0.0, 0.0], [0.0, 0.0, 1.0]),
    ];
    let mut floats = Vec::new();
    let mut indices = Vec::new();
    for (face, (n, u, v)) in faces.iter().enumerate() {
        let (n, u, v) = (Vec3::from(*n), Vec3::from(*u), Vec3::from(*v));
        for (su, sv) in [(-0.5, -0.5), (0.5, -0.5), (0.5, 0.5), (-0.5, 0.5)] {
            let p = n * 0.5 + u * su + v * sv;
            floats.extend_from_slice(&[p.x, p.y, p.z, n.x, n.y, n.z, color[0], color[1], color[2]]);
        }
        let base = face as u32 * 4;
        indices.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    }
    r.create_mesh(&MeshData {
        vertices: &pack(&floats),
        indices: &indices,
        layout: PipelineKind::VertexColor.vertex_layout(),
    })
}

/// A unit cube on the textured layout, each face mapping the whole texture.
pub fn textured_cube<R: RenderDevice>(r: &mut R) -> MeshHandle {
    let faces: [([f32; 3], [f32; 3], [f32; 3]); 6] = [
        ([0.0, 0.0, 1.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]),
        ([0.0, 0.0, -1.0], [-1.0, 0.0, 0.0], [0.0, 1.0, 0.0]),
        ([1.0, 0.0, 0.0], [0.0, 0.0, -1.0], [0.0, 1.0, 0.0]),
        ([-1.0, 0.0, 0.0], [0.0, 0.0, 1.0], [0.0, 1.0, 0.0]),
        ([0.0, 1.0, 0.0], [1.0, 0.0, 0.0], [0.0, 0.0, -1.0]),
        ([0.0, -1.0, 0.0], [1.0, 0.0, 0.0], [0.0, 0.0, 1.0]),
    ];
    let mut floats = Vec::new();
    let mut indices = Vec::new();
    for (face, (n, u, v)) in faces.iter().enumerate() {
        let (n, u, v) = (Vec3::from(*n), Vec3::from(*u), Vec3::from(*v));
        for (su, sv) in [(-0.5, -0.5), (0.5, -0.5), (0.5, 0.5), (-0.5, 0.5)] {
            let p = n * 0.5 + u * su + v * sv;
            floats.extend_from_slice(&[p.x, p.y, p.z, n.x, n.y, n.z, su + 0.5, 0.5 - sv]);
        }
        let base = face as u32 * 4;
        indices.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    }
    r.create_mesh(&MeshData {
        vertices: &pack(&floats),
        indices: &indices,
        layout: PipelineKind::Textured.vertex_layout(),
    })
}

/// An upward-facing rectangle at height `y` over `x0..x1` × `z0..z1`.
pub fn ground<R: RenderDevice>(
    r: &mut R,
    [x0, x1, z0, z1]: [f32; 4],
    y: f32,
    color: [f32; 3],
) -> MeshHandle {
    let corner = |x: f32, z: f32| [x, y, z, 0.0, 1.0, 0.0, color[0], color[1], color[2]];
    let floats: Vec<f32> = [
        corner(x0, z1),
        corner(x1, z1),
        corner(x1, z0),
        corner(x0, z0),
    ]
    .concat();
    r.create_mesh(&MeshData {
        vertices: &pack(&floats),
        indices: &[0, 1, 2, 0, 2, 3],
        layout: PipelineKind::VertexColor.vertex_layout(),
    })
}

/// [`ground`] on the textured layout, its texture repeating every `tile`.
pub fn textured_ground<R: RenderDevice>(
    r: &mut R,
    [x0, x1, z0, z1]: [f32; 4],
    y: f32,
    tile: f32,
) -> MeshHandle {
    let corner = |x: f32, z: f32| [x, y, z, 0.0, 1.0, 0.0, x / tile, z / tile];
    let floats: Vec<f32> = [
        corner(x0, z1),
        corner(x1, z1),
        corner(x1, z0),
        corner(x0, z0),
    ]
    .concat();
    r.create_mesh(&MeshData {
        vertices: &pack(&floats),
        indices: &[0, 1, 2, 0, 2, 3],
        layout: PipelineKind::Textured.vertex_layout(),
    })
}

/// An 8×8 checker of two colours, 8-bit RGBA.
fn checker(a: [u8; 4], b: [u8; 4]) -> Vec<u8> {
    (0..64)
        .flat_map(|i| if (i % 8 + i / 8) % 2 == 0 { a } else { b })
        .collect()
}

fn lit_box<R: RenderDevice + FrameRecorder>(r: &mut R) {
    let (vertex_color, _) = pipelines(r);
    let mesh = cube(r, [0.9, 0.1, 0.1]);
    camera(r, Vec3::new(0.0, 0.0, 3.0), Vec3::ZERO);
    r.begin_frame();
    r.set_pipeline(vertex_color);
    let rotation = Quat::from_rotation_y(0.5) * Quat::from_rotation_x(0.3);
    r.draw_mesh(
        mesh,
        &Transform::from_position_rotation(Vec3::ZERO, rotation),
        &MaterialParams::default(),
    );
    r.submit();
}

fn textured<R: RenderDevice + FrameRecorder>(r: &mut R) {
    let (_, textured) = pipelines(r);
    let floor = textured_ground(r, [-40.0, 40.0, -80.0, 4.0], 0.0, 2.0);
    let block = textured_cube(r);
    let checks = r.create_texture(&TextureData {
        width: 8,
        height: 8,
        rgba8: &checker([230, 200, 120, 255], [40, 70, 120, 255]),
        color_space: ColorSpace::Srgb,
    });
    camera(r, Vec3::new(0.0, 2.0, 4.0), Vec3::new(0.0, 0.5, -6.0));
    r.begin_frame();
    r.set_pipeline(textured);
    r.bind_texture(checks);
    r.draw_mesh(floor, &Transform::identity(), &MaterialParams::default());
    let tint = MaterialParams {
        base_color: [1.0, 0.6, 0.6, 1.0],
        ..MaterialParams::default()
    };
    let rotation = Quat::from_rotation_y(0.7);
    r.draw_mesh(
        block,
        &Transform::from_position_rotation(Vec3::new(0.0, 0.8, -1.0), rotation),
        &tint,
    );
    r.submit();
}

fn overlay<R: RenderDevice + FrameRecorder>(r: &mut R) {
    // Quadrants of four colours, linear and sRGB.
    let pattern: Vec<u8> = (0..16)
        .flat_map(|i| match (i % 4) / 2 + 2 * ((i / 4) / 2) {
            0 => [255, 64, 32, 255],
            1 => [32, 255, 96, 255],
            2 => [48, 96, 255, 255],
            _ => [240, 240, 64, 255],
        })
        .collect();
    let linear = r.create_texture(&TextureData {
        width: 4,
        height: 4,
        rgba8: &pattern,
        color_space: ColorSpace::Linear,
    });
    let srgb = r.create_texture(&TextureData {
        width: 4,
        height: 4,
        rgba8: &pattern,
        color_space: ColorSpace::Srgb,
    });
    // A disc's signed distance: 0.5 at its rim, over 4 texels either side.
    let sdf: Vec<u8> = (0..16 * 16)
        .flat_map(|i| {
            let (x, y) = ((i % 16) as f32 + 0.5 - 8.0, (i / 16) as f32 + 0.5 - 8.0);
            let d = ((5.0 - (x * x + y * y).sqrt()) / 4.0 * 0.5 + 0.5).clamp(0.0, 1.0);
            let v = (d * 255.0).round() as u8;
            [v, v, v, 255]
        })
        .collect();
    let disc = r.create_texture(&TextureData {
        width: 16,
        height: 16,
        rgba8: &sdf,
        color_space: ColorSpace::Linear,
    });
    r.begin_frame();
    let quad = |rect, color, fill| OverlayQuad {
        rect,
        uv: [0.0, 0.0, 1.0, 1.0],
        color,
        fill,
    };
    r.draw_overlay_quad(&OverlayQuad::solid(
        [4.0, 4.0, 20.0, 12.0],
        [0.9, 0.2, 0.3, 1.0],
    ));
    r.draw_overlay_quad(&quad(
        [28.0, 4.0, 16.0, 16.0],
        [1.0; 4],
        OverlayFill::Textured(linear),
    ));
    r.draw_overlay_quad(&quad(
        [48.0, 4.0, 16.0, 16.0],
        [1.0; 4],
        OverlayFill::Textured(srgb),
    ));
    r.draw_overlay_quad(&quad(
        [68.0, 2.0, 24.0, 24.0],
        [1.0, 1.0, 0.8, 1.0],
        OverlayFill::Sdf(disc),
    ));
    r.draw_overlay_quad(&OverlayQuad::solid(
        [8.0, 30.0, 40.0, 24.0],
        [0.1, 0.4, 0.9, 0.6],
    ));
    r.draw_overlay_quad(&OverlayQuad::solid(
        [28.0, 40.0, 40.0, 20.0],
        [1.0, 0.8, 0.1, 0.5],
    ));
    r.submit();
}

fn sun<R: RenderDevice + FrameRecorder>(r: &mut R) {
    r.set_sun_sky(&SunSky {
        sun_elevation_deg: 8.0,
        sun_azimuth_deg: 0.0,
        ..SunSky::default()
    });
    camera(r, Vec3::ZERO, Vec3::new(0.0, 0.0, -1.0));
    r.begin_frame();
    r.submit();
}

fn shadows<R: RenderDevice + FrameRecorder>(r: &mut R) {
    let (vertex_color, textured) = pipelines(r);
    let caster = cube(r, [0.8, 0.8, 0.85]);
    let east = ground(r, [0.0, 4.0, -4.0, 4.0], 0.0, [0.75, 0.72, 0.68]);
    let west = textured_ground(r, [-4.0, 0.0, -4.0, 4.0], 0.0, 1.0);
    let texture = r.create_texture(&TextureData {
        width: 2,
        height: 2,
        rgba8: &[210u8, 200, 190, 255].repeat(4),
        color_space: ColorSpace::Linear,
    });
    r.set_sun_sky(&SunSky {
        sun_elevation_deg: 40.0,
        sun_azimuth_deg: 250.0,
        ..SunSky::default()
    });
    camera(r, Vec3::new(1.5, 5.0, 6.0), Vec3::new(0.0, 0.0, 0.0));
    r.begin_frame();
    r.set_pipeline(textured);
    r.bind_texture(texture);
    r.draw_mesh(west, &Transform::identity(), &MaterialParams::default());
    r.set_pipeline(vertex_color);
    r.draw_mesh(east, &Transform::identity(), &MaterialParams::default());
    let rotation = Quat::from_rotation_y(0.4);
    r.draw_mesh(
        caster,
        &Transform::from_position_rotation(Vec3::new(0.3, 1.2, 0.0), rotation),
        &MaterialParams::default(),
    );
    r.submit();
}

/// A shadowed cube on the ground, as the camera sees it, and with `extras`
/// two cubes it does not see: one 10 km away, which neither the camera nor
/// the sun can see, and one under the ground behind the camera, which still
/// casts into the shadow map (hidden by the ground, so it darkens nothing).
/// Two draws reach the scene pass either way; the shadow pass draws three
/// with the extras.
pub fn out_of_sight<R: RenderDevice + FrameRecorder>(r: &mut R, extras: bool) {
    let (vertex_color, _) = pipelines(r);
    let caster = cube(r, [0.8, 0.8, 0.85]);
    let floor = ground(r, [-4.0, 4.0, -4.0, 4.0], 0.0, [0.75, 0.72, 0.68]);
    r.set_sun_sky(&SunSky {
        sun_elevation_deg: 40.0,
        sun_azimuth_deg: 250.0,
        ..SunSky::default()
    });
    let eye = Vec3::new(1.5, 5.0, 6.0);
    camera(r, eye, Vec3::ZERO);
    r.begin_frame();
    r.set_pipeline(vertex_color);
    let material = MaterialParams::default();
    r.draw_mesh(floor, &Transform::identity(), &material);
    r.draw_mesh(
        caster,
        &Transform::from_position(Vec3::new(0.3, 1.2, 0.0)),
        &material,
    );
    if extras {
        let far = Transform::from_position(Vec3::new(10_000.0, 0.0, 0.0));
        r.draw_mesh(caster, &far, &material);
        let behind = Transform::from_position(eye + Vec3::new(0.0, -8.0, 3.0));
        r.draw_mesh(caster, &behind, &material);
    }
    r.submit();
}

fn lights<R: RenderDevice + FrameRecorder>(r: &mut R) {
    let (vertex_color, _) = pipelines(r);
    let floor = ground(r, [-8.0, 8.0, -10.0, 4.0], 0.0, [0.6, 0.6, 0.6]);
    let block = cube(r, [0.7, 0.7, 0.7]);
    r.set_sun_sky(&SunSky {
        sun_elevation_deg: 5.0,
        sun_azimuth_deg: 200.0,
        sun_intensity: 0.05,
        sky_fill: 0.05,
        ..SunSky::default()
    });
    camera(r, Vec3::new(0.0, 3.0, 5.0), Vec3::new(0.0, 0.0, -2.0));
    r.begin_frame();
    r.set_pipeline(vertex_color);
    r.draw_mesh(floor, &Transform::identity(), &MaterialParams::default());
    for x in [-2.5, 0.0, 2.5] {
        r.draw_mesh(
            block,
            &Transform::from_position(Vec3::new(x, 0.5, -2.0)),
            &MaterialParams::default(),
        );
    }
    r.add_light(&Light::point(
        Vec3::new(-1.2, 1.0, -0.5),
        [1.0, 0.5, 0.2],
        3.0,
        6.0,
    ));
    r.add_light(&Light::spot(
        Vec3::new(2.0, 3.0, 0.0),
        Vec3::new(0.0, -1.0, -0.4),
        [0.3, 0.6, 1.0],
        6.0,
        10.0,
        15.0,
        30.0,
    ));
    r.submit();
}

fn clear_coat<R: RenderDevice + FrameRecorder>(r: &mut R) {
    let (vertex_color, _) = pipelines(r);
    let dark = cube(r, [0.05, 0.08, 0.2]);
    camera(r, Vec3::new(0.0, 0.8, 3.2), Vec3::ZERO);
    r.begin_frame();
    r.set_pipeline(vertex_color);
    let coat = MaterialParams {
        clearcoat: 1.0,
        ..MaterialParams::default()
    };
    let rotation = Quat::from_rotation_y(0.6) * Quat::from_rotation_x(0.25);
    r.draw_mesh(
        dark,
        &Transform::from_position_rotation(Vec3::new(-0.7, 0.0, 0.0), rotation),
        &coat,
    );
    let glow = MaterialParams {
        emissive: [0.9, 0.5, 0.1],
        ..MaterialParams::default()
    };
    r.draw_mesh(
        dark,
        &Transform::from_position_rotation(Vec3::new(0.8, 0.0, -0.3), rotation),
        &glow,
    );
    r.submit();
}

fn atmosphere<R: RenderDevice + FrameRecorder>(r: &mut R) {
    r.set_sun_sky(&SunSky {
        sun_elevation_deg: 20.0,
        sun_azimuth_deg: 180.0,
        ..SunSky::default()
    });
    r.set_atmosphere(&Atmosphere {
        visibility: 0.8,
        rainbow: Some(Rainbow {
            elevation_deg: -20.0,
            azimuth_deg: 0.0,
            strength: 1.0,
        }),
        bolt: Some(Bolt {
            azimuth_deg: 25.0,
            height_deg: 30.0,
            seed: 7,
            light: [2.0, 2.0, 2.4],
        }),
    });
    // Looking north, away from the sun, at the antisolar point's bow.
    camera(r, Vec3::ZERO, Vec3::new(0.0, 0.35, -1.0));
    r.begin_frame();
    r.submit();
}

fn fog<R: RenderDevice + FrameRecorder>(r: &mut R) {
    let (vertex_color, _) = pipelines(r);
    let block = cube(r, [0.3, 0.6, 0.3]);
    let road = ground(r, [-3.0, 3.0, -300.0, 2.0], 0.0, [0.3, 0.3, 0.32]);
    camera(r, Vec3::new(0.0, 1.5, 2.0), Vec3::new(0.0, 1.0, -50.0));
    r.begin_frame();
    r.set_pipeline(vertex_color);
    r.draw_mesh(road, &Transform::identity(), &MaterialParams::default());
    for i in 0..12 {
        let z = -20.0 - 22.0 * i as f32;
        let side = if i % 2 == 0 { -2.0 } else { 2.0 };
        let model = Mat4::from_scale_rotation_translation(
            Vec3::new(1.5, 3.0, 1.5),
            Quat::IDENTITY,
            Vec3::new(side, 1.5, z),
        );
        r.draw_mesh_matrix(block, model, &MaterialParams::default());
    }
    r.submit();
}

/// Sparks, smoke and marks on the road, as a game makes them, over `frames`
/// frames at 60 a second: a burst of bright sparks thrown up, streaking and
/// bouncing off the ground (additive); a moving emitter puffing grey smoke
/// that grows and fades (alpha); and dark squares lying flat on the ground,
/// turned (alpha, flat). Each frame advances the particles, then draws a grey
/// ground and a cube; the last is the one to read.
pub fn particles<R: RenderDevice + FrameRecorder + ParticleSystem>(r: &mut R, frames: u32) {
    let (vertex_color, _) = pipelines(r);
    let road = ground(r, [-6.0, 6.0, -12.0, 4.0], 0.0, [0.35, 0.35, 0.37]);
    let block = cube(r, [0.2, 0.3, 0.7]);
    let sparks = r.create_emitter(&EmitterParams {
        lifetime: [0.5, 0.9],
        speed: [2.0, 4.0],
        direction: Vec3::new(0.3, 1.0, 0.2),
        spread_deg: 50.0,
        radius: 0.05,
        gravity: Vec3::new(0.0, -9.8, 0.0),
        floor: Some(Floor {
            height: 0.0,
            bounce: 0.4,
            friction: 0.3,
        }),
        size: [0.06, 0.03],
        color: [[6.0, 3.0, 0.8, 1.0], [2.0, 0.4, 0.1, 0.0]],
        stretch: 0.04,
        ..EmitterParams::default()
    });
    r.place_emitter(
        sparks,
        &Transform::from_position(Vec3::new(-0.8, 0.2, 0.0)),
        Vec3::ZERO,
    );
    r.emit(sparks, 150);
    let smoke = r.create_emitter(&EmitterParams {
        rate: 90.0,
        lifetime: [0.8, 1.2],
        speed: [0.3, 0.8],
        spread_deg: 30.0,
        radius: 0.1,
        inherit: 0.2,
        drag: 0.8,
        size: [0.25, 0.9],
        color: [[0.55, 0.55, 0.58, 0.7], [0.4, 0.4, 0.42, 0.0]],
        blend: ParticleBlend::Alpha,
        ..EmitterParams::default()
    });
    let marks = r.create_emitter(&EmitterParams {
        lifetime: [5.0, 5.0],
        speed: [0.0, 0.0],
        spread_deg: 0.0,
        radius: 0.6,
        size: [0.3, 0.3],
        color: [[0.02, 0.02, 0.02, 0.8], [0.02, 0.02, 0.02, 0.8]],
        blend: ParticleBlend::Alpha,
        facing: ParticleFacing::Flat,
        ..EmitterParams::default()
    });
    r.place_emitter(
        marks,
        &Transform::from_position_rotation(
            Vec3::new(1.2, 0.01, 0.5),
            Quat::from_rotation_y(0.6) * Quat::from_rotation_x(-std::f32::consts::FRAC_PI_2),
        ),
        Vec3::ZERO,
    );
    r.emit(marks, 12);
    camera(r, Vec3::new(0.0, 1.6, 4.0), Vec3::new(0.0, 0.5, 0.0));
    let dt = 1.0 / 60.0;
    for frame in 0..frames {
        let x = 0.6 - frame as f32 * 0.04;
        r.place_emitter(
            smoke,
            &Transform::from_position(Vec3::new(x, 0.3, -0.5)),
            Vec3::new(-2.4, 0.0, 0.0),
        );
        r.advance_particles(dt);
        r.begin_frame();
        r.set_pipeline(vertex_color);
        r.draw_mesh(road, &Transform::identity(), &MaterialParams::default());
        r.draw_mesh(
            block,
            &Transform::from_position_rotation(
                Vec3::new(0.3, 0.5, -1.5),
                Quat::from_rotation_y(0.4),
            ),
            &MaterialParams::default(),
        );
        r.submit();
    }
}
