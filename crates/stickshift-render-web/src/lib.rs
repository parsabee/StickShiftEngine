// Copyright (c) 2026 Parsa Bagheri
//
// This software is released under the Apache-2.0 License.

//! The WebGPU implementation of Stick Shift Engine's render seam.
//!
//! [`WebGpuRenderer`] implements [`RenderDevice`](stickshift_render_api::RenderDevice),
//! [`FrameRecorder`](stickshift_render_api::FrameRecorder) and
//! [`ParticleSystem`](stickshift_render_api::ParticleSystem) over
//! [`wgpu`](https://wgpu.rs), so a game renders in a browser canvas through the
//! same seam it renders through on Metal. Built for `wasm32-unknown-unknown` it
//! drives the browser's WebGPU; built natively (macOS) it runs on wgpu's Metal
//! backend, which is how its tests render offscreen and compare frames with the
//! Metal renderer's.
//!
//! # Matching the Metal backend
//!
//! Both backends make the same decisions through `stickshift-render-shared`
//! (light clusters, shadow fit, uniform layouts, de-indexing), and the WGSL
//! shaders in `shaders/` are a line-by-line port of `stickshift-render`'s
//! `rasterization.metal`: the same gradient sky with its sun, rainbow and
//! lightning; the same lighting, clear coat, height fog and tonemap; the same
//! shadow map with receiver-plane-biased PCF; the same clustered point and spot
//! lights; the GPU particles (two compute kernels, then an instanced draw per
//! blend); 4× MSAA. A frame renders as the Metal one does, to within rounding
//! (the tests hold the two to a pixel tolerance).
//!
//! The particle pipelines are built apart, in an error scope: a browser whose
//! WebGPU rejects them draws every frame without particles, and
//! [`WebGpuRenderer::particle_error`] says why.
//!
//! # Not supported
//!
//! - **Frame capture** for recording is not offered: `capture_frame` returns
//!   `false`.
//! - **GPU frame times** are not measured: `last_gpu_frame_time` is `None`.
//!
//! # Creating one
//!
//! ```no_run
//! # async fn demo() -> Result<(), stickshift_render_web::WebGpuError> {
//! use stickshift_render_web::WebGpuRenderer;
//! // Offscreen, for tests and tools: read the frame back with `read_pixels`.
//! let renderer = WebGpuRenderer::new_offscreen(640, 360).await?;
//! # let _ = renderer;
//! # Ok(())
//! # }
//! ```
//!
//! In a browser, pass the canvas (`wgpu::SurfaceTarget::Canvas`) to
//! [`WebGpuRenderer::new`]. The constructors are `async` because WebGPU hands
//! out its adapter and device asynchronously.

#![deny(missing_docs)]

mod error;
mod mips;
mod particles;
mod pipelines;
mod pod;
mod renderer;

pub use error::WebGpuError;
pub use renderer::WebGpuRenderer;
