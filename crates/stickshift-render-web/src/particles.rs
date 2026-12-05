// Copyright (c) 2026 Parsa Bagheri
//
// This software is released under the Apache-2.0 License.

//! **Particles** on the GPU: the Metal backend's particle pass in wgpu.
//!
//! `stickshift-render-shared`'s [`ParticlePlanner`](stickshift_render_shared::particles::ParticlePlanner)
//! decides, on the CPU, what each frame spawns and which slots of the ring are
//! live ([`ParticleFrame`]). This module does the rest, as the Metal backend
//! does: the particles live only in one GPU ring of [`MAX_PARTICLES`] slots;
//! each frame a compute pass runs `particle_update` over the particles already
//! there and `particle_spawn` over the new ones; and the scene pass draws the
//! live slots as instanced quads, one draw per blend in use, after the geometry
//! and before the overlay.
//!
//! The shaders are their own modules (`shaders/particles.wgsl` with
//! `particle_compute.wgsl`, and with the scene's prelude and
//! `particle_draw.wgsl`), and [`ParticleGpu::new`] builds everything inside a
//! validation error scope. A browser whose WebGPU rejects any of it gets no
//! particles rather than no frame: the renderer keeps scheduling them, as the
//! seam says, and draws everything else.

use stickshift_math::glam::{Mat4, Vec3};
use stickshift_render_api::{MAX_EMITTERS, MAX_PARTICLES};
use stickshift_render_shared::particles::{
    ParticleFrame, ParticleStep, ParticleView, EMITTER_UNIFORMS_SIZE, MAX_SPAWN_BATCHES,
    SPAWN_BATCH_SIZE,
};

use crate::pipelines::{buffer_entry, scene_depth, uniform_entry, MSAA_SAMPLES};
use crate::pod::{bytes_of, slice_bytes};

/// The particle compute kernels.
const COMPUTE_SOURCE: &str = concat!(
    include_str!("../shaders/particles.wgsl"),
    include_str!("../shaders/particle_compute.wgsl")
);

/// The particle draw: the scene's prelude (its colour management, light block
/// and fog), then the particle draw.
const DRAW_SOURCE: &str = concat!(
    include_str!("../shaders/common.wgsl"),
    include_str!("../shaders/scene.wgsl"),
    include_str!("../shaders/particles.wgsl"),
    include_str!("../shaders/particle_draw.wgsl")
);

/// Bytes one particle takes in the ring (`Particle` in the shaders).
const PARTICLE_SIZE: u64 = 48;

/// Threads per workgroup of the kernels (`PARTICLE_THREADS` in
/// `particle_compute.wgsl`).
const PARTICLE_THREADS: u32 = 64;

/// The view buffer's slot per blend: a uniform binding's offset alignment.
const VIEW_STRIDE: u64 = 256;

/// The particle pipelines, and the buffers and bind groups they read: the
/// ring (held by the bind groups), the emitter table, the spawn batches, the
/// kernels' step and the draw's views.
pub(crate) struct ParticleGpu {
    update: wgpu::ComputePipeline,
    spawn: wgpu::ComputePipeline,
    additive: wgpu::RenderPipeline,
    alpha: wgpu::RenderPipeline,
    emitter_buffer: wgpu::Buffer,
    spawn_buffer: wgpu::Buffer,
    step_buffer: wgpu::Buffer,
    /// One [`ParticleView`] per blend, additive first, a slot apart.
    view_buffer: wgpu::Buffer,
    compute_group: wgpu::BindGroup,
    /// The draw's group 1 for each blend, additive first.
    draw_groups: [wgpu::BindGroup; 2],
}

impl ParticleGpu {
    /// Build the particle pipelines, drawing into colour targets of
    /// `color_format` with the scene's `frame_layout` as group 0, and their
    /// buffers. `Err` with the device's message if it rejects any of it.
    pub async fn new(
        device: &wgpu::Device,
        frame_layout: &wgpu::BindGroupLayout,
        color_format: wgpu::TextureFormat,
    ) -> Result<Self, String> {
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let built = Self::build(device, frame_layout, color_format);
        match scope.pop().await {
            None => Ok(built),
            Some(error) => Err(error.to_string()),
        }
    }

    fn build(
        device: &wgpu::Device,
        frame_layout: &wgpu::BindGroupLayout,
        color_format: wgpu::TextureFormat,
    ) -> Self {
        let compute = wgpu::ShaderStages::COMPUTE;
        let compute_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("particle kernels"),
            entries: &[
                buffer_entry(0, compute, false),
                buffer_entry(1, compute, true),
                uniform_entry(2, compute, size_of::<ParticleStep>() as u64, false),
                buffer_entry(3, compute, true),
            ],
        });
        // Group 1 of the draw starts at binding 1, clear of the scene module's
        // `draw` at group 1, binding 0.
        let vertex = wgpu::ShaderStages::VERTEX;
        let draw_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("particle draw"),
            entries: &[
                buffer_entry(1, vertex, true),
                buffer_entry(2, vertex, true),
                uniform_entry(3, vertex, size_of::<ParticleView>() as u64, false),
            ],
        });
        let layout = |label: &str, groups: &[&wgpu::BindGroupLayout]| {
            let groups: Vec<_> = groups.iter().map(|g| Some(*g)).collect();
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(label),
                bind_group_layouts: &groups,
                immediate_size: 0,
            })
        };
        let compute_pipeline_layout = layout("particle kernels", &[&compute_layout]);
        let draw_pipeline_layout = layout("particle draw", &[frame_layout, &draw_layout]);

        // Two kernels: move the particles there, spawn the new ones.
        let compute_module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("particle kernels"),
            source: wgpu::ShaderSource::Wgsl(COMPUTE_SOURCE.into()),
        });
        let kernel = |entry_point: &str| {
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(entry_point),
                layout: Some(&compute_pipeline_layout),
                module: &compute_module,
                entry_point: Some(entry_point),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                cache: None,
            })
        };
        let update = kernel("particle_update");
        let spawn = kernel("particle_spawn");

        // One instanced draw per blend, into the 4× MSAA scene pass,
        // depth-tested and never written: particles hide behind the scene and
        // hide nothing. Additive adds the particle's light and keeps the
        // frame's alpha; alpha covers source-over, like the overlay.
        let draw_module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("particle draw"),
            source: wgpu::ShaderSource::Wgsl(DRAW_SOURCE.into()),
        });
        let draw = |fragment: &str, blend: wgpu::BlendState| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(fragment),
                layout: Some(&draw_pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &draw_module,
                    entry_point: Some("particle_vertex_main"),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    buffers: &[],
                },
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: Some(scene_depth(false, wgpu::CompareFunction::Less)),
                multisample: wgpu::MultisampleState {
                    count: MSAA_SAMPLES,
                    mask: !0,
                    alpha_to_coverage_enabled: false,
                },
                fragment: Some(wgpu::FragmentState {
                    module: &draw_module,
                    entry_point: Some(fragment),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: color_format,
                        blend: Some(blend),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        let add = |src_factor, dst_factor| wgpu::BlendComponent {
            src_factor,
            dst_factor,
            operation: wgpu::BlendOperation::Add,
        };
        use wgpu::BlendFactor::{One, OneMinusSrcAlpha, SrcAlpha, Zero};
        let additive = draw(
            "particle_additive_fragment",
            wgpu::BlendState {
                color: add(One, One),
                alpha: add(Zero, One),
            },
        );
        let alpha = draw(
            "particle_alpha_fragment",
            wgpu::BlendState {
                color: add(SrcAlpha, OneMinusSrcAlpha),
                alpha: add(One, OneMinusSrcAlpha),
            },
        );

        let buffer = |label: &str, size: u64, usage: wgpu::BufferUsages| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size,
                usage: usage | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        };
        let storage = wgpu::BufferUsages::STORAGE;
        let uniform = wgpu::BufferUsages::UNIFORM;
        // The ring starts zeroed: every slot a dead particle (age 0, lifetime 0).
        let ring = buffer(
            "particle ring",
            MAX_PARTICLES as u64 * PARTICLE_SIZE,
            storage,
        );
        let emitter_buffer = buffer(
            "emitter table",
            (MAX_EMITTERS * EMITTER_UNIFORMS_SIZE) as u64,
            storage,
        );
        let spawn_buffer = buffer(
            "spawn batches",
            (MAX_SPAWN_BATCHES * SPAWN_BATCH_SIZE) as u64,
            storage,
        );
        let step_buffer = buffer("particle step", size_of::<ParticleStep>() as u64, uniform);
        let view_buffer = buffer("particle views", 2 * VIEW_STRIDE, uniform);

        let compute_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("particle kernels"),
            layout: &compute_layout,
            entries: &[
                entry(0, ring.as_entire_binding()),
                entry(1, emitter_buffer.as_entire_binding()),
                entry(2, step_buffer.as_entire_binding()),
                entry(3, spawn_buffer.as_entire_binding()),
            ],
        });
        let draw_group = |blend: u64| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("particle draw"),
                layout: &draw_layout,
                entries: &[
                    entry(1, ring.as_entire_binding()),
                    entry(2, emitter_buffer.as_entire_binding()),
                    entry(
                        3,
                        wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                            buffer: &view_buffer,
                            offset: blend * VIEW_STRIDE,
                            size: wgpu::BufferSize::new(size_of::<ParticleView>() as u64),
                        }),
                    ),
                ],
            })
        };
        let draw_groups = [draw_group(0), draw_group(1)];

        Self {
            update,
            spawn,
            additive,
            alpha,
            emitter_buffer,
            spawn_buffer,
            step_buffer,
            view_buffer,
            compute_group,
            draw_groups,
        }
    }

    /// Upload the frame's work: the emitter table, the spawn batches, the
    /// kernels' step and the draw's view for each blend, projected with
    /// `view_projection` from `camera` (the camera the frame is lit with).
    pub fn upload(
        &self,
        queue: &wgpu::Queue,
        work: &ParticleFrame,
        view_projection: Mat4,
        camera: [f32; 3],
    ) {
        let emitters = &work.emitters[..work.emitters.len().min(MAX_EMITTERS)];
        if !emitters.is_empty() {
            queue.write_buffer(&self.emitter_buffer, 0, slice_bytes(emitters));
        }
        let spawns = &work.spawns[..work.spawns.len().min(MAX_SPAWN_BATCHES)];
        if !spawns.is_empty() {
            queue.write_buffer(&self.spawn_buffer, 0, slice_bytes(spawns));
        }
        let step = ParticleStep {
            shift_dt: work.shift.extend(work.dt).to_array(),
            window: [
                work.update.first,
                work.update.count,
                MAX_PARTICLES as u32,
                work.spawn_count,
            ],
            spawn: [work.spawn_first, spawns.len() as u32, 0, 0],
        };
        queue.write_buffer(&self.step_buffer, 0, bytes_of(&step));
        if work.draw.count > 0 {
            for blend in 0..2u64 {
                let view = ParticleView {
                    view_projection: view_projection.to_cols_array_2d(),
                    camera: [camera[0], camera[1], camera[2], blend as f32],
                    window: [work.draw.first, work.draw.count, MAX_PARTICLES as u32, 0],
                };
                queue.write_buffer(&self.view_buffer, blend * VIEW_STRIDE, bytes_of(&view));
            }
        }
    }

    /// Encode the frame's **particle pass**: `particle_update` over the
    /// particles already there, then `particle_spawn` over the new ones.
    /// Nothing to move and nothing to spawn encodes nothing.
    pub fn encode_compute(&self, encoder: &mut wgpu::CommandEncoder, work: &ParticleFrame) {
        let moving = work.dt > 0.0 || work.shift != Vec3::ZERO;
        let update = work.update.count > 0 && moving;
        if !update && work.spawn_count == 0 {
            return;
        }
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("particle pass"),
            timestamp_writes: None,
        });
        pass.set_bind_group(0, &self.compute_group, &[]);
        if update {
            pass.set_pipeline(&self.update);
            pass.dispatch_workgroups(work.update.count.div_ceil(PARTICLE_THREADS), 1, 1);
        }
        if work.spawn_count > 0 {
            pass.set_pipeline(&self.spawn);
            pass.dispatch_workgroups(work.spawn_count.div_ceil(PARTICLE_THREADS), 1, 1);
        }
    }

    /// Draw the live particles on the scene `pass`, whose group 0 is
    /// `frame_group`: one instanced six-vertex quad per live slot, per blend in
    /// use.
    pub fn draw(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        frame_group: &wgpu::BindGroup,
        work: &ParticleFrame,
    ) {
        if work.draw.count == 0 {
            return;
        }
        let (additive, alpha) = work.blends;
        for (in_use, pipeline, group) in [
            (additive, &self.additive, &self.draw_groups[0]),
            (alpha, &self.alpha, &self.draw_groups[1]),
        ] {
            if in_use {
                pass.set_pipeline(pipeline);
                pass.set_bind_group(0, frame_group, &[]);
                pass.set_bind_group(1, group, &[]);
                pass.draw(0..6, 0..work.draw.count);
            }
        }
    }
}

/// A bind group entry: `resource` at `binding`.
fn entry(binding: u32, resource: wgpu::BindingResource<'_>) -> wgpu::BindGroupEntry<'_> {
    wgpu::BindGroupEntry { binding, resource }
}
