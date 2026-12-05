// Copyright (c) 2026 Parsa Bagheri
//
// This software is released under the Apache-2.0 License.

//! Byte views of the plain-data structs this backend uploads.
//!
//! wgpu takes uploads as `&[u8]`. The structs uploaded are `#[repr(C)]` runs of
//! `f32`s and `u32`s laid out by `stickshift-render-shared` (or here), so their
//! bytes are their contents; [`Pod`] marks exactly those types, and the size
//! assertions below catch a padding byte creeping in.

use stickshift_render_shared::lights::{ClusterInfo, GpuLight};
use stickshift_render_shared::particles::{
    EmitterUniforms, ParticleStep, ParticleView, SpawnBatch,
};
use stickshift_render_shared::vertex::{LightUniforms, MaterialUniforms, SkyUniforms, Uniforms};

/// A type whose every byte is initialised data: `#[repr(C)]` (or a primitive),
/// no padding, no pointers.
///
/// # Safety
///
/// Implement only for such types; [`bytes_of`] reads every byte of a value.
pub(crate) unsafe trait Pod: Copy {}

/// `value`'s bytes.
pub(crate) fn bytes_of<T: Pod>(value: &T) -> &[u8] {
    slice_bytes(std::slice::from_ref(value))
}

/// The bytes of every value in `values`, in order.
pub(crate) fn slice_bytes<T: Pod>(values: &[T]) -> &[u8] {
    // SAFETY: `T: Pod` has no padding, so all `size_of_val(values)` bytes are
    // initialised, and the slice borrows `values` for its whole lifetime.
    unsafe { std::slice::from_raw_parts(values.as_ptr().cast::<u8>(), size_of_val(values)) }
}

/// One draw's uniforms as the scene shaders read them (`Draw` in
/// `scene.wgsl`): the transforms, emission and clear coat, then the textured
/// pipeline's base-colour factor. 224 bytes, in one 256-byte slot.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub(crate) struct DrawUniforms {
    pub uniforms: Uniforms,
    pub material: MaterialUniforms,
}

/// One vertex of the overlay pass (`OverlayVertexIn` in `overlay.wgsl`):
/// position in pixels, atlas UV, RGBA tint, fill mode.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub(crate) struct OverlayVertex {
    pub position: [f32; 2],
    pub uv: [f32; 2],
    pub color: [f32; 4],
    pub mode: f32,
}

// SAFETY: each is `#[repr(C)]` over `f32`s / `u32`s (or a primitive), and the
// assertions below pin each size to the sum of its fields, so none has padding.
unsafe impl Pod for LightUniforms {}
unsafe impl Pod for SkyUniforms {}
unsafe impl Pod for ClusterInfo {}
unsafe impl Pod for GpuLight {}
unsafe impl Pod for DrawUniforms {}
unsafe impl Pod for OverlayVertex {}
unsafe impl Pod for EmitterUniforms {}
unsafe impl Pod for SpawnBatch {}
unsafe impl Pod for ParticleStep {}
unsafe impl Pod for ParticleView {}
unsafe impl Pod for [u32; 2] {}
unsafe impl Pod for u16 {}

const _: () = assert!(size_of::<LightUniforms>() == 256);
const _: () = assert!(size_of::<SkyUniforms>() == 3 * 16);
const _: () = assert!(size_of::<ClusterInfo>() == 2 * 16);
const _: () = assert!(size_of::<GpuLight>() == 4 * 16);
const _: () = assert!(size_of::<Uniforms>() == 3 * 64 + 16);
const _: () = assert!(size_of::<MaterialUniforms>() == 16);
const _: () = assert!(size_of::<DrawUniforms>() == 224);
const _: () = assert!(size_of::<OverlayVertex>() == 9 * 4);
const _: () = assert!(size_of::<EmitterUniforms>() == 8 * 16);
const _: () = assert!(size_of::<SpawnBatch>() == 5 * 16);
const _: () = assert!(size_of::<ParticleStep>() == 3 * 16);
const _: () = assert!(size_of::<ParticleView>() == 64 + 2 * 16);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_are_the_values_in_order() {
        let pair: [u32; 2] = [1, 0x0302_0100];
        let mut expected = 1u32.to_ne_bytes().to_vec();
        expected.extend_from_slice(&0x0302_0100u32.to_ne_bytes());
        assert_eq!(bytes_of(&pair), expected.as_slice());
        assert_eq!(slice_bytes(&[1u16, 2u16]).len(), 4);
    }

    #[test]
    fn a_draw_fits_one_uniform_slot() {
        let slot = stickshift_render_shared::vertex::UNIFORM_RING_STRIDE as usize;
        assert!(size_of::<DrawUniforms>() <= slot);
    }
}
