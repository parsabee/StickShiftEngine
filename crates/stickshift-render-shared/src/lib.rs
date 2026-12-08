// Copyright (c) 2026 Parsa Bagheri
//
// This software is released under the Apache-2.0 License.

//! The platform-free CPU side of Stick Shift Engine's renderers.
//!
//! Everything a render backend decides on the CPU, with no GPU API in sight, so
//! every backend below the render seam decides it the same way and it is tested
//! without a GPU:
//!
//! - [`cull`]: the bounding spheres and frustums that leave out the draws a
//!   pass cannot see.
//! - [`lights`]: binning a frame's point and spot lights into screen clusters,
//!   and the GPU layout the shaders read them from.
//! - [`shadow`]: fitting the sun's shadow frustum to the camera, and the shadow
//!   distance and map size the settings pick.
//! - [`particles`]: scheduling emission (rates, bursts, trails) and the GPU
//!   layout of emitters and spawn batches.
//! - [`vertex`]: the vertex and uniform structs, byte for byte as the shaders
//!   read them, and the uniform ring's stride.
//! - [`deindex`]: expanding indexed meshes into the flat vertex lists the
//!   backends draw.
//! - [`registry`]: generational handle tables for meshes, textures and pipelines.
//!
//! The Metal backend, `stickshift-render`, re-exports these modules under its
//! own name, so `stickshift_render::lights` and the rest still resolve.

#![deny(missing_docs)]

pub mod cull;
pub mod deindex;
pub mod lights;
pub mod particles;
pub mod registry;
pub mod shadow;
pub mod vertex;

pub use registry::{Registry, RegistryError};
pub use vertex::{LightUniforms, MaterialUniforms, Uniforms, Vertex};
