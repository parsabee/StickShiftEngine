// Copyright (c) 2026 Parsa Bagheri
//
// This software is released under the Apache-2.0 License.

//! Raw-Metal implementation of the `stickshift-render-api` seam for Stick Shift Engine.
//!
//! This crate is the concrete render backend that lives **below** the render
//! seam (`docs/ARCHITECTURE.md` §2). It is the *only* engine crate that depends
//! on `metal`; everything above the seam talks to the `stickshift-render-api` traits
//! and therefore never imports a Metal type. It migrates the prototype's
//! rasterization renderer.
//!
//! # The backend and the seam
//!
//! [`MetalRenderer`] implements both halves of the seam —
//! [`RenderDevice`](stickshift_render_api::RenderDevice) (load-time resource
//! create/destroy) and [`FrameRecorder`](stickshift_render_api::FrameRecorder)
//! (per-frame `begin_frame` / `draw_mesh` / `submit`) — so it automatically
//! satisfies `stickshift-core`'s `Renderer` marker trait via that crate's blanket
//! impl. `stickshift-core` does **not** depend on this crate: the game binary
//! constructs a [`MetalRenderer`] and hands it to the engine as a
//! `Box<dyn Renderer>`, keeping `metal` out of `stickshift-core`'s dependency tree.
//!
//! ## Mesh / uniform / draw mapping
//!
//! - `create_mesh` uploads (deindexes) geometry into a **persistent** Metal
//!   vertex buffer **once**, at load time, and stores it in a generational
//!   [`Registry`] keyed by the returned [`MeshHandle`](stickshift_render_api::MeshHandle).
//!   This is the "upload once, reference by handle" rule.
//! - `create_pipeline` selects one of the two built-in pipelines (Phong or textured).
//! - `draw_mesh(handle, transform, material)` looks the persistent vertex buffer
//!   up by handle (**no per-frame mesh allocation**), computes an MVP from the
//!   seam-provided view-projection and this instance's transform, writes it into the persistent
//!   uniform ring (no per-frame allocation), and
//!   records a triangle draw. A stale/freed handle is a defined no-op, never a
//!   silent wrong-buffer draw (see [`RegistryError`]).
//! - `begin_frame` acquires the color attachment (drawable or offscreen
//!   texture) and uploads the frame's light; draws are *recorded* and `submit`
//!   encodes the frame's two passes (shadow, then scene — see below), then
//!   presents (windowed) or synchronizes for readback (offscreen).
//!
//! # Camera (via the seam)
//!
//! The backend does **not** own a camera. The view-projection matrix arrives
//! through the seam once per frame via
//! [`FrameRecorder::set_view_projection`](stickshift_render_api::FrameRecorder::set_view_projection):
//! the game (or engine loop) computes it from a
//! [`stickshift_camera::Camera`](https://docs.rs/stickshift-camera) and pushes it before
//! the first `draw_mesh`. `draw_mesh` combines the stored view-projection with
//! each draw's model transform to form the MVP. The previously-inlined
//! minimal camera was deleted with this migration.
//!
//! The camera's **world position** arrives the same way, via
//! [`FrameRecorder::set_camera_position`](stickshift_render_api::FrameRecorder::set_camera_position),
//! because a matrix alone cannot say where the eye is and specular
//! needs to know. Both are sticky and describe one camera; the backend folds them
//! into the frame's light block as it opens each frame.
//!
//! # Sun and sky (via the seam)
//!
//! Lighting is likewise not the backend's choice. A
//! [`SunSky`](stickshift_render_api::SunSky) — sun elevation/azimuth, colour,
//! intensity, sky fill, and the sky gradient — is pushed through
//! [`FrameRecorder::set_sun_sky`](stickshift_render_api::FrameRecorder::set_sun_sky)
//! and uploaded per frame. The backend derives the light direction from
//! the angles once and uses that single vector for both the shading and the sun
//! disc the sky pass draws, so they cannot disagree. Until something pushes one,
//! the default is the `Default` impl of [`SunSky`](stickshift_render_api::SunSky).
//!
//! # Shadows
//!
//! The sun casts real shadows through a single fitted shadow map. Each frame is
//! two render passes: a **depth-only shadow pass** from the sun (every recorded
//! draw is a caster) into a stored `Depth32Float` map, then the **scene pass**,
//! whose untextured and textured lit shaders both sample it. The light's
//! orthographic projection is refitted every frame to the camera's visible slab
//! and snapped to whole texels so it never shimmers, and it is derived from the
//! same [`SunSky`](stickshift_render_api::SunSky) direction the shading uses. The
//! fitting, bias and filtering live (and are unit-tested, GPU-free) in
//! [`shadow`]; the pass wiring and its TBDR store-action reasoning in
//! [`backend`]. Nothing about shadows crosses the seam: a game gets them by
//! drawing and setting a sun.
//!
//! # Particles
//!
//! [`ParticleSystem`](stickshift_render_api::ParticleSystem) is implemented on
//! the GPU. The particles live only in one ring buffer; each frame's command
//! buffer runs two compute kernels before its render passes (move the particles
//! there, spawn the new ones), and the scene pass draws the live slots as
//! instanced quads after its geometry. What to spawn and which slots are live
//! is planned on the CPU in [`particles`], with no Metal and unit-tested; the
//! pass wiring is in [`backend`].
//!
//! # Shader compilation
//!
//! By default shaders compile at runtime via `include_str!` + `new_library_with_source`,
//! which needs no toolchain beyond the Command Line Tools. The `precompiled-shaders`
//! feature instead embeds a `.metallib` compiled ahead of time by `build.rs` and loads
//! it with `new_library_with_data`, so nothing is compiled at runtime; building it
//! requires the Metal toolchain (full Xcode; see `scripts/preflight.sh --metallib`). Release
//! builds turn it on.

#![deny(missing_docs)]

pub mod backend;
pub mod error;
pub mod frame_sync;

// The CPU side, shared with every backend (`stickshift-render-shared`), under the
// paths it had when it lived here.
pub use stickshift_render_shared::{cull, deindex, lights, particles, registry, shadow, vertex};

pub use backend::{FrameSkip, MetalRenderer, Readback};
pub use error::{RenderError, MAX_TEXTURE_DIMENSION};
pub use registry::{Registry, RegistryError};
pub use vertex::{LightUniforms, MaterialUniforms, Uniforms, Vertex};
